#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 PlatypuxOS contributors
"""读写 UEFI 的 db 变量：列条目、加证书、删旧证书、备份还原、装回出厂密钥、探测固件。

固件把 db 存成一串 EFI_SIGNATURE_LIST，efivarfs 又在前面加了 4 字节属性。
这里只做三件事：把这段字节拆开看懂、按规则筛一遍、按固件要求写回去。

写回分两种情况：
  * SetupMode=1：固件还没装 PK，直接写data，不需要认证；
  * SetupMode=0：必须带上 EFI_VARIABLE_AUTHENTICATION_2，用 KEK 私钥对
    "GUID + 变量名 + 属性 + 新数据" 做 PKCS#7 签名。没有 KEK 私钥就只能
    先去固件设置里清掉 PK，或者手上留着当初 enroll 的那把 KEK。

db 变量不存在不是错误。清过密钥的主板就是 SetupMode=1 加四个变量（PK、KEK、
db、dbx）全空，只留下固件只读的 PKDefault 之类。这种机器上 enroll 会现场
建一个 db，并以固件的 dbDefault 为底——空 db 才是把厂商证书全丢掉的坏选择。

任何一次写入之前都会把原变量整段备份到 /var/lib/platypux/efidb/，
`restore` 可以把备份原样打回去。
"""

import argparse
import errno
import fcntl
import hashlib
import os
import struct
import subprocess
import sys
import tempfile
import time
import uuid

GLOBAL_VAR = uuid.UUID("8be4df61-93ca-11d2-aa0d-00e098032b8c")
IMAGE_SECURITY_DB = uuid.UUID("d719b2cb-3d3a-4596-a3bc-dad00e67656f")
# 测试用 EFIDB_EFIVARS 指到临时目录，生产环境留空即可。
EFIVARS = os.environ.get("EFIDB_EFIVARS", "/sys/firmware/efi/efivars")
BACKUP_DIR = os.environ.get("EFIDB_BACKUP", "/var/lib/platypux/efidb")
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

CERT_SHA256 = uuid.UUID("c1c41626-504c-4092-aca9-41f936934328")
CERT_X509 = uuid.UUID("a5c059a1-94e4-4aa7-87b5-ab155c2bf072")
# EFI_CERT_TYPE_PKCS7_GUID，WIN_CERTIFICATE_UEFI_GUID 里的证书类型
CERT_TYPE_PKCS7 = uuid.UUID("4a3ca68b-7728-48b1-a3f7-b1d18b5c0f99")

ATTR_NV = 0x1
ATTR_BS = 0x2
ATTR_RT = 0x4
ATTR_TIME_AUTH = 0x20
ATTR_APPEND = 0x40

# PK/KEK/db/dbx 的正常属性：非易失 + boot service + runtime。
DB_ATTRS = ATTR_NV | ATTR_BS | ATTR_RT

VAR_DB = "db-%s" % IMAGE_SECURITY_DB
VAR_DBX = "dbx-%s" % IMAGE_SECURITY_DB
VAR_KEK = "KEK-%s" % GLOBAL_VAR
VAR_PK = "PK-%s" % GLOBAL_VAR
VAR_SETUP_MODE = "SetupMode-%s" % GLOBAL_VAR
VAR_SECURE_BOOT = "SecureBoot-%s" % GLOBAL_VAR

# `factory` 装回去的顺序：dbx、KEK、最后 PK。
# 写 PK 就是退出 setup mode 的那一刻，之后任何一次 KEK/db 写入都要签名，
# 所以 PK 必须排在最后，前面每一步失败都还来得及停手。
FACTORY_ORDER = (VAR_DBX, VAR_KEK, VAR_PK)


class Fail(Exception):
    pass


# ---------------------------------------------------------------- efivarfs IO


def var_path(name):
    return os.path.join(EFIVARS, name)


def read_var(name):
    """返回 (attributes, data)。变量不存在时 attributes 为 None。"""
    try:
        with open(var_path(name), "rb") as f:
            raw = f.read()
    except FileNotFoundError:
        return None, b""
    if len(raw) < 4:
        return None, b""
    return struct.unpack("<I", raw[:4])[0], raw[4:]


def one_byte(name):
    attrs, data = read_var(name)
    if attrs is None or not data:
        return None
    return data[0]


def base_of(name):
    """db-<guid> → db，只用来打印。"""
    return name.partition("-")[0]


def default_of(name):
    """db-<guid> → dbDefault-<全局 GUID>。

    固件自带的出厂密钥副本一律挂在 EFI_GLOBAL_VARIABLE 下，跟变量自己
    的 GUID 无关：dbDefault 是 8be4df61-...，不是 d719b2cb-...。
    """
    return "%sDefault-%s" % (name.partition("-")[0], GLOBAL_VAR)


# `dump` 可以导出的变量。Default 那几个是固件自带的出厂副本，本身就已经是
# 一份合法的 EFI Signature List，导出来就能直接喂给固件或 efi-updatevar。
DUMP_VARS = {
    "db": VAR_DB,
    "dbx": VAR_DBX,
    "KEK": VAR_KEK,
    "PK": VAR_PK,
    "dbDefault": default_of(VAR_DB),
    "dbxDefault": default_of(VAR_DBX),
    "KEKDefault": default_of(VAR_KEK),
    "PKDefault": default_of(VAR_PK),
}


def type_label(t):
    """ESL 头里的类型 GUID 换个能读的名字。"""
    known = {CERT_SHA256: "SHA256", CERT_X509: "X509", CERT_TYPE_PKCS7: "PKCS7"}
    return known.get(t, str(t))


# efivarfs 会给“固件声明为只读”的变量挂上 immutable 标志，内核在 inode 层
# 就返回 EPERM，root 也一样。db 在不少主板上就是这样（lsattr 里那个 i）。
# 写法跟 efi-updatevar/sbctl 那套一样：写之前 chattr -i，写完挂回去。
FS_IOC_GETFLAGS = 0x80086601
FS_IOC_SETFLAGS = 0x40086602
FS_IMMUTABLE_FL = 0x00000010


def _file_flags(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        return struct.unpack("<I", fcntl.ioctl(fd, FS_IOC_GETFLAGS, b"\0\0\0\0"))[0]
    finally:
        os.close(fd)


def _set_file_flags(path, flags):
    fd = os.open(path, os.O_RDONLY)
    try:
        fcntl.ioctl(fd, FS_IOC_SETFLAGS, struct.pack("<I", flags))
    finally:
        os.close(fd)


def unset_immutable(path):
    """清掉 immutable 标志，返回原值（0 表示本来没有）。"""
    if not os.path.exists(path):
        return 0
    try:
        flags = _file_flags(path)
        if not flags & FS_IMMUTABLE_FL:
            return 0
        _set_file_flags(path, flags & ~FS_IMMUTABLE_FL)
        return FS_IMMUTABLE_FL
    except OSError as e:
        # 没有这个 ioctl 的文件系统，退回命令行工具。
        if subprocess.run(["chattr", "-i", path], capture_output=True).returncode != 0:
            raise Fail(
                "cannot clear the immutable flag on %s (%s); run 'chattr -i' as root"
                % (os.path.basename(path), e.strerror)
            )
        return FS_IMMUTABLE_FL


def restore_immutable(path, saved):
    """把写之前清掉的标志挂回去。失败不影响已经写好的数据。"""
    if not saved or not os.path.exists(path):
        return
    try:
        _set_file_flags(path, _file_flags(path) | FS_IMMUTABLE_FL)
    except OSError:
        subprocess.run(["chattr", "+i", path], capture_output=True)


def _write_hint(e):
    if e.errno in (errno.EPERM, errno.EACCES):
        return (
            " (still immutable, or the firmware wants an authenticated update:"
            " pass --kek-key/--kek-cert, or clear PK to re-enter setup mode)"
        )
    if e.errno == errno.EROFS:
        return " (efivarfs is read-only: mount -o remount,rw /sys/firmware/efi/efivars)"
    if e.errno == errno.EINVAL:
        return (
            " (the firmware rejected the payload: wrong attribute bits, a variable it"
            " does not accept from the OS, or a signature it cannot verify;"
            " run 'sudo tools/efidb.py probe' to see what it does accept)"
        )
    return ""


def write_var(name, attrs, data):
    """直接写 efivarfs。调用前必须确认自己在 SetupMode 或已经签好名。

    整段一次 write() 进去：efivarfs 每接一次 write 就往固件里 SetVariable 一次，
    拆成"先写 4 字节属性、再写数据"会让固件先看到一个空变量——新建变量时
    更糟，第一次写就把它定成了 0 字节。
    """
    path = var_path(name)
    saved = unset_immutable(path)
    if saved:
        print("unset immutable flag on %s (kernel/firmware marks it read-only)" % name)
    payload = struct.pack("<I", attrs) + data
    try:
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o644)
        try:
            n = os.write(fd, payload)
        finally:
            os.close(fd)
        if n != len(payload):
            raise Fail(
                "wrote %d of %d bytes to %s; the firmware refused the update"
                % (n, len(payload), name)
            )
        # 写进去再读回来：固件悄悄截断的话，这里不吭声就是下一次开不了机。
        _, got = read_var(name)
        if got != data:
            raise Fail(
                "wrote %d bytes to %s but read back %d; the firmware refused or "
                "truncated the update" % (len(data), name, len(got))
            )
    except OSError as e:
        raise Fail("cannot write %s: %s%s" % (name, e.strerror, _write_hint(e)))
    finally:
        restore_immutable(path, saved)


# ------------------------------------------------------------------ ESL 解析


class Entry:
    __slots__ = ("type", "owner", "data")

    def __init__(self, type_, owner, data):
        self.type = type_
        self.owner = owner
        self.data = data

    def fingerprint(self):
        if self.type == CERT_X509:
            return hashlib.sha256(self.data).hexdigest()
        if self.type == CERT_SHA256:
            return self.data.hex()
        return hashlib.sha256(self.data).hexdigest()

    def subject(self):
        if self.type != CERT_X509:
            return ""
        try:
            out = subprocess.run(
                ["openssl", "x509", "-inform", "DER", "-noout", "-subject"],
                input=self.data,
                capture_output=True,
                check=True,
            ).stdout.decode()
        except (subprocess.CalledProcessError, FileNotFoundError):
            return ""
        return out.strip().removeprefix("subject=").strip()


class SignatureList:
    __slots__ = ("type", "header", "entries")

    def __init__(self, type_, header, entries):
        self.type = type_
        self.header = header
        self.entries = entries

    def to_bytes(self):
        # 一张表里所有条目必须等长：长度写在表头，固件按它切片。调用方
        # 保证同表同长（split_by_length 已经拆过了）。
        if not self.entries:
            return b""
        sig_size = 16 + len(self.entries[0].data)
        size = 28 + len(self.header) + sig_size * len(self.entries)
        out = bytearray()
        out += self.type.bytes_le
        out += struct.pack("<III", size, len(self.header), sig_size)
        out += self.header
        for e in self.entries:
            if 16 + len(e.data) != sig_size:
                raise Fail("entries of one list must have the same size")
            out += e.owner.bytes_le
            out += e.data
        return bytes(out)


def parse_lists(blob):
    lists = []
    off = 0
    while off + 28 <= len(blob):
        type_ = uuid.UUID(bytes_le=blob[off : off + 16])
        list_size, header_size, sig_size = struct.unpack(
            "<III", blob[off + 16 : off + 28]
        )
        if list_size < 28 + header_size or off + list_size > len(blob):
            raise Fail("signature list at offset %d has an impossible size" % off)
        if sig_size < 16:
            raise Fail("signature list at offset %d has sig_size %d" % (off, sig_size))
        header = blob[off + 28 : off + 28 + header_size]
        body = blob[off + 28 + header_size : off + list_size]
        if len(body) % sig_size:
            raise Fail(
                "signature list at offset %d: body %d bytes is not a multiple of %d"
                % (off, len(body), sig_size)
            )
        entries = []
        for i in range(0, len(body) - sig_size + 1, sig_size):
            chunk = body[i : i + sig_size]
            owner = uuid.UUID(bytes_le=chunk[:16])
            entries.append(Entry(type_, owner, chunk[16:]))
        lists.append(SignatureList(type_, header, entries))
        off += list_size
    if off != len(blob):
        raise Fail("trailing %d bytes after the last signature list" % (len(blob) - off))
    return lists


def split_by_length(lists):
    """把长条目和短条目拆成不同的表，to_bytes 才能写出合法的 SignatureSize。"""
    out = []
    for l in lists:
        buckets = {}
        for e in l.entries:
            buckets.setdefault(len(e.data), []).append(e)
        for entries in buckets.values():
            out.append(SignatureList(l.type, l.header, entries))
    return out


def flatten(lists):
    return b"".join(l.to_bytes() for l in split_by_length(lists))


def all_entries(lists):
    for l in lists:
        for e in l.entries:
            yield e


# --------------------------------------------------------------- 认证写入


def efi_time():
    t = time.gmtime()
    return struct.pack(
        "<HBBBBBBIhBB",
        t.tm_year,
        t.tm_mon,
        t.tm_mday,
        t.tm_hour,
        t.tm_min,
        t.tm_sec,
        0,
        0,
        0,
        0,
        0,
    )


def sign_variable(guid, name, attrs, data, key, cert):
    """构造 EFI_VARIABLE_AUTHENTICATION_2 前置块。

    签名对象按 UEFI 规范拼：VendorGuid + 变量名（UTF-16LE，不带结尾 0）
    + Attributes + 新数据。顺序写反了固件只会回 EFI_SECURITY_VIOLATION，
    不会告诉你哪儿错了。
    """
    content = guid.bytes_le + name.encode("utf-16-le") + struct.pack("<I", attrs) + data
    with tempfile.TemporaryDirectory() as tmp:
        src = os.path.join(tmp, "content")
        dst = os.path.join(tmp, "content.p7")
        with open(src, "wb") as f:
            f.write(content)
        subprocess.run(
            [
                "openssl",
                "cms",
                "-sign",
                "-binary",
                "-noattr",
                "-md",
                "sha256",
                "-in",
                src,
                "-signer",
                cert,
                "-inkey",
                key,
                "-outform",
                "DER",
                "-out",
                dst,
            ],
            check=True,
            capture_output=True,
        )
        with open(dst, "rb") as f:
            p7 = f.read()

    win_cert = struct.pack("<IHH", 24 + len(p7), 0x0200, 0x0EF1)
    win_cert += CERT_TYPE_PKCS7.bytes_le
    win_cert += p7
    return efi_time() + win_cert


def backup_var(name, attrs, data):
    os.makedirs(BACKUP_DIR, mode=0o700, exist_ok=True)
    stamp = time.strftime("%Y%m%d-%H%M%S") + "-%06d" % (time.time_ns() // 1000 % 1000000)
    path = os.path.join(BACKUP_DIR, "%s-%s.bin" % (name.split("-")[0], stamp))
    with open(path, "wb") as f:
        f.write(struct.pack("<I", attrs))
        f.write(data)
    os.chmod(path, 0o600)
    return path


def own_signing_key():
    """仓库里那把签名密钥，setup mode 下补认证信封时用。

    setup mode 里固件不验证签名者是谁（没有 PK/KEK 可比），所以拿自己的
    db.key 签一个信封，对"只收信封"的固件是够用的。
    """
    keys = os.environ.get("KEYS") or os.path.join(REPO, "keys")
    key = os.path.join(keys, "db.key")
    cert = os.path.join(keys, "db.crt")
    if os.path.isfile(key) and os.path.isfile(cert):
        return key, cert
    return None


def commit(guid, name, attrs, data, kek_key, kek_cert):
    """写回一个变量，返回备份文件路径；变量原本不存在时返回 None。

    备份的是**写之前**的那份内容：`restore` 靠它把变量打回去，存新数据等于
    什么都没存。变量本来就不存在（清过密钥的机器）时没有可备份的东西。
    """
    old_attrs, old_data = read_var(name)
    path = None
    if old_attrs is None:
        print("%s does not exist yet, a new variable will be created" % base_of(name))
    else:
        path = backup_var(name, old_attrs, old_data)
    setup = one_byte(VAR_SETUP_MODE)
    if setup == 1:
        try:
            write_var(name, attrs & ~ATTR_TIME_AUTH, data)
            return path
        except Fail as plain_err:
            # 有的固件（AMI 居多）连 setup mode 也要认证信封，哪怕它根本不验证
            # 签名者是谁，裸写一律回 EFI_INVALID_PARAMETER。补一个信封再试一次。
            cred = (kek_key, kek_cert) if kek_key and kek_cert else own_signing_key()
            if not cred:
                raise
            print("plain write refused, retrying with an authentication header")
            try:
                blob = sign_variable(guid, name, attrs | ATTR_TIME_AUTH, data, cred[0], cred[1])
                write_var(name, attrs | ATTR_TIME_AUTH, blob + data)
            except Fail as auth_err:
                raise Fail("%s; the authenticated retry failed too: %s" % (plain_err, auth_err))
            return path
    if not kek_key or not kek_cert:
        raise Fail(
            "SetupMode=0 and no KEK key given: pass --kek-key/--kek-cert, "
            "or clear PK in firmware setup to re-enter setup mode"
        )
    blob = sign_variable(guid, name, attrs | ATTR_TIME_AUTH, data, kek_key, kek_cert)
    write_var(name, attrs | ATTR_TIME_AUTH, blob + data)
    return path


# --------------------------------------------------------------------- 子命令


def factory_db_lists():
    """db 不存在时，拿固件的 dbDefault 当底。

    空 db 不是"干净"，而是把厂商证书全丢了：之后只要有人 enroll PK，
    shim/grub 立刻起不来。dbDefault 是固件自带的那份出厂内容，用它起步是
    最不容易把机器变成砖的选择。
    """
    _, ddata = read_var(default_of(VAR_DB))
    if not ddata:
        return []
    lists = parse_lists(ddata)
    print(
        "db is empty, starting from the firmware's dbDefault (%d entries)"
        % sum(len(l.entries) for l in lists)
    )
    return lists


def load_db():
    """读 db，返回 (attrs, raw, lists, exists)。

    db 不存在有两种原因，不能混为一谈：
      * SetupMode=1：固件还没有 PK，规范允许此时直接建 db，当前内容就是空表；
      * SetupMode=0：用户模式却没有 db，说明密钥被清了一半，写什么都会被拒。
    """
    attrs, data = read_var(VAR_DB)
    if attrs is not None:
        return attrs, data, parse_lists(data), True
    if not os.path.isdir(EFIVARS):
        raise Fail("%s does not exist; is this a UEFI machine?" % EFIVARS)
    if one_byte(VAR_SETUP_MODE) == 1:
        return DB_ATTRS, b"", [], False
    raise Fail(
        "db does not exist while SetupMode=0: the firmware is in user mode but has no "
        "signature database; restore or clear the keys in firmware setup first"
    )


def read_cert_der(path):
    """读证书，PEM 就转成 DER；已经是 DER 的原样返回。"""
    with open(path, "rb") as f:
        blob = f.read()
    if blob.lstrip()[:1] != b"-":  # 不是 "-----BEGIN"，当 DER 用
        return blob
    return subprocess.run(
        ["openssl", "x509", "-outform", "DER"],
        input=blob,
        capture_output=True,
        check=True,
    ).stdout


def cmd_esl(args):
    """自己拼一份 EFI Signature List，写成固件能直接吃的 db/dbx 文件。

    固件的 UEFI 设置页只认"EFI Signature List"这种二进制，不认 PEM 证书；
    `--sha256` 走 EFI_CERT_SHA256_GUID（条目 = owner GUID + 32 字节摘要），
    `--x509` 走 EFI_CERT_X509_GUID（条目 = owner GUID + DER 证书）。

    `--owner` 改条目里的 owner GUID。固件不用它做判断（只当"谁放的"标记），
    所以自己进 UEFI 菜单载入的文件，GUID 跟固件自带的那份不同完全没问题。
    """
    owner = uuid.UUID(int=0)
    if args.owner and args.owner.lower() not in ("zero", "0"):
        try:
            owner = uuid.UUID(args.owner)
        except ValueError:
            raise Fail("--owner wants a GUID like 4f1c3f2e-..., got '%s'" % args.owner)

    groups = []
    if args.sha256:
        blobs = []
        for p in args.sha256:
            with open(p, "rb") as f:
                blobs.append((p, hashlib.sha256(f.read()).digest()))
        groups.append((CERT_SHA256, "SHA256", blobs))
    if args.x509:
        groups.append((CERT_X509, "X509", [(p, read_cert_der(p)) for p in args.x509]))
    if not groups:
        raise Fail("give --sha256 <file...> and/or --x509 <cert...>")

    base = []
    if args.base:
        # --base 可以是变量名（dbDefault 这类），也可以是一个现成的 ESL 文件。
        # 固件设置页的"从文件载入 db"多半是整份替换，光带自己的条目会把
        # 厂商证书一起冲掉，Fedora 的 shim 就起不来了。
        if os.path.isfile(args.base):
            with open(args.base, "rb") as f:
                base = parse_lists(f.read())
        else:
            vname = DUMP_VARS.get(args.base)
            if vname is None:
                raise Fail(
                    "--base: no such file or variable '%s' (try %s)"
                    % (args.base, ", ".join(sorted(DUMP_VARS)))
                )
            _, bdata = read_var(vname)
            if not bdata:
                raise Fail("--base: %s is missing or empty" % args.base)
            base = parse_lists(bdata)
        print(
            "base: %s, %d list(s), %d entries"
            % (args.base, len(base), sum(len(l.entries) for l in base))
        )

    data = flatten(
        base
        + [
            SignatureList(type_, b"", [Entry(type_, owner, b) for _, b in blobs])
            for type_, _, blobs in groups
        ]
    )
    # 自检：写出去的东西得能被自己读回来，否则固件更读不懂。
    if flatten(parse_lists(data)) != data:
        raise Fail("internal error: the generated signature list does not round-trip")

    kinds = []
    for l in parse_lists(data):
        if type_label(l.type) not in kinds:
            kinds.append(type_label(l.type))
    print(
        "%s: EFI Signature List, %s, total size: %d bytes"
        % (args.out or "esl", " + ".join(kinds), len(data))
    )
    if owner.int:
        print("  owner  %s" % owner)
    for label, blobs in [(label, blobs) for _, label, blobs in groups]:
        for p, b in blobs:
            shown = b.hex() if len(b) == 32 else hashlib.sha256(b).hexdigest() + " (der)"
            print("  %s  %s  %s" % (label, shown, p))
    if not args.out:
        print("no --out given, nothing written")
        return 0
    with open(args.out, "wb") as f:
        f.write(data)
    print(
        "wrote %s: %d bytes, sha256 %s"
        % (args.out, len(data), hashlib.sha256(data).hexdigest())
    )
    return 0


def cmd_dump(args):
    """把一个变量的载荷（纯 EFI Signature List）写成文件。

    写之前先 parse 一遍：固件是照着表头里的 list_size / signature_size 切片的，
    格式不对的话导出去也是个炸弹，不如现在就炸在屏幕上看得到。
    """
    name = DUMP_VARS.get(args.var)
    if name is None:
        raise Fail(
            "unknown variable '%s'; pick one of %s"
            % (args.var, ", ".join(sorted(DUMP_VARS)))
        )
    attrs, data = read_var(name)
    if attrs is None:
        raise Fail("%s not found (%s)" % (args.var, var_path(name)))
    if not data:
        raise Fail("%s exists but is empty" % args.var)

    lists = parse_lists(data)
    kinds = []
    for l in lists:
        label = type_label(l.type)
        if label not in kinds:
            kinds.append(label)
    print(
        "%s: EFI Signature List, %s, total size: %d bytes"
        % (args.var, " + ".join(kinds), len(data))
    )
    for i, l in enumerate(lists):
        sig_size = 16 + len(l.entries[0].data) if l.entries else 0
        print(
            "  list %d: %s, header %d bytes, %d entries, signature size %d, "
            "list size %d"
            % (
                i,
                type_label(l.type),
                len(l.header),
                len(l.entries),
                sig_size,
                28 + len(l.header) + sig_size * len(l.entries),
            )
        )
    if args.out:
        with open(args.out, "wb") as f:
            f.write(data)
        print(
            "wrote %s: %d bytes, sha256 %s"
            % (args.out, len(data), hashlib.sha256(data).hexdigest())
        )
    return 0


def cmd_list(args):
    attrs, data, lists, exists = load_db()
    if not exists:
        print("db does not exist (SetupMode=1: there is no signature database yet)")
        _, ddata = read_var(default_of(VAR_DB))
        if ddata:
            n = sum(len(l.entries) for l in parse_lists(ddata))
            print("'enroll' would start from dbDefault, which holds %d entries" % n)
        return 0
    print("db: %d bytes, attributes 0x%02x" % (len(data), attrs))
    for l in lists:
        print("list %s (%d entries)" % (l.type, len(l.entries)))
        for e in l.entries:
            subject = e.subject()
            if subject:
                print("  %s  %s" % (e.fingerprint()[:16], subject))
            else:
                print("  %s  hash %s" % (e.fingerprint()[:16], e.data[:32].hex()))


def cmd_drop(args):
    attrs, data, lists, exists = load_db()
    patterns = [p.lower() for p in args.subject]
    fps = {p.lower() for p in args.fingerprint}

    removed = []
    kept = []
    for l in lists:
        survivors = []
        for e in l.entries:
            subject = e.subject().lower()
            hit = any(p in subject for p in patterns) if patterns else False
            if e.fingerprint().lower() in fps:
                hit = True
            if hit:
                removed.append(e)
            else:
                survivors.append(e)
        if survivors:
            kept.append(SignatureList(l.type, l.header, survivors))

    if not removed:
        # 清过密钥的机器上 db 整个不存在，这不是失败：只是没有旧证书可删。
        print("nothing to drop" if exists else "nothing to drop (db does not exist)")
        return 0
    for e in removed:
        print("drop %s %s" % (e.fingerprint()[:16], e.subject()))
    if args.dry_run:
        print("dry run, db left untouched")
        return 0
    path = commit(IMAGE_SECURITY_DB, VAR_DB, attrs, flatten(kept), args.kek_key, args.kek_cert)
    if path:
        print("backup: %s" % path)
    print("db now has %d entries" % sum(len(l.entries) for l in kept))
    return 0


def cmd_enroll(args):
    with open(args.cert, "rb") as f:
        pem = f.read()
    der = subprocess.run(
        ["openssl", "x509", "-outform", "DER"],
        input=pem,
        capture_output=True,
        check=True,
    ).stdout
    fp = hashlib.sha256(der).hexdigest()

    attrs, data, lists, exists = load_db()
    if not exists:
        lists = factory_db_lists()
    for e in all_entries(lists):
        if e.fingerprint().lower() == fp:
            print("certificate already enrolled: %s" % fp[:16])
            return 0

    # 新条目单独成表，owner 留全零：规范允许，固件不拿 owner 做判断。
    lists.append(SignatureList(CERT_X509, b"", [Entry(CERT_X509, uuid.UUID(int=0), der)]))
    if args.dry_run:
        print("would enroll %s" % fp)
        print("dry run, db left untouched")
        return 0
    path = commit(IMAGE_SECURITY_DB, VAR_DB, attrs, flatten(lists), args.kek_key, args.kek_cert)
    print("enrolled %s" % fp)
    if path:
        print("backup: %s" % path)
    return 0


def cmd_factory(args):
    """把固件自带的出厂 PK/KEK/dbx 装回去。

    清过密钥的机器（SetupMode=1，四个变量全空）上 db 可以靠 enroll 现场建，
    但 Secure Boot 要真正生效必须有一个 PK：没有 PK，固件永远停在 setup mode，
    签名校验形同虚设。这里装的都是固件自己的只读 *Default 变量，效果接近 BIOS
    里的"恢复出厂密钥"，区别是 db 里已经有我们的证书，不会被一起冲掉。
    """
    mode = one_byte(VAR_SETUP_MODE)
    if mode != 1:
        raise Fail(
            "firmware is not in setup mode (SetupMode=%s): PK/KEK can only be replaced "
            "while no PK is enrolled" % (mode if mode is not None else "?")
        )

    installed = 0
    for name in FACTORY_ORDER:
        attrs, _ = read_var(name)
        if attrs is not None:
            print("keep %s (already installed)" % base_of(name))
            continue
        source = default_of(name)
        _, ddata = read_var(source)
        if not ddata:
            raise Fail(
                "this firmware ships no %s; use the firmware setup menu to restore "
                "factory keys" % base_of(source)
            )
        # 先把默认值当签名表解析一遍：把一段垃圾写进 PK，就再也回不到 setup mode。
        parse_lists(ddata)
        print("install %s from %s (%d bytes)" % (base_of(name), base_of(source), len(ddata)))
        if args.dry_run:
            continue
        guid = IMAGE_SECURITY_DB if name == VAR_DBX else GLOBAL_VAR
        try:
            path = commit(guid, name, DB_ATTRS, ddata, None, None)
        except Fail as e:
            # dbx 是吊销名单，写不进去不该把"离开 setup mode"这条路堵死。
            if name == VAR_DBX:
                print("warning: dbx not installed (%s); this machine keeps no revocation list" % e)
                continue
            raise
        if path:
            print("backup: %s" % path)
        installed += 1

    if args.dry_run:
        print("dry run, firmware variables left untouched")
        return 0
    if installed == 0:
        print("nothing to do: PK/KEK/dbx are all installed already")
        return 0
    attrs, data = read_var(VAR_DB)
    if attrs is None or not data:
        # 装上 PK 之后固件就会开始校验；db 空着等于谁都不信，连 shim 都起不来。
        print("warning: db is empty; enroll the certificate that signed your EFI files")
        print("         before switching Secure Boot on, or nothing will boot")
    print("PK enrolled: the firmware leaves setup mode on the next boot")
    print("Secure Boot itself is a firmware setting; switch it on there.")
    return 0


def cmd_probe(args):
    """写几个一次性变量，探测固件到底允许哪些写。

    清过密钥的主板偶尔连 db/dbx 都拒（AMI 会回 EFI_INVALID_PARAMETER）。这里
    只回答两件事：普通 NV 变量能不能新建（不能的话 efidb 做什么都没用），
    以及单个变量最大能有多长（dbx 的出厂默认就有 10KB）。
    """
    if not os.path.isdir(EFIVARS):
        raise Fail("%s does not exist; is this a UEFI machine?" % EFIVARS)
    if not os.access(EFIVARS, os.W_OK):
        # 不然每条写都被内核按权限拒掉，读起来像是固件不让写。
        raise Fail("%s is not writable; run this as root" % EFIVARS)
    print(
        "SetupMode=%s  SecureBoot=%s"
        % (one_byte(VAR_SETUP_MODE), one_byte(VAR_SECURE_BOOT))
    )
    guid = uuid.uuid4()
    accepted = 0
    refused = None
    for size in (8, 1024, 4096, 8192, 16384):
        name = "PlatypuxProbe-%s" % guid
        try:
            write_var(name, DB_ATTRS, b"\x5a" * size)
        except Fail as e:
            refused = (size, e)
            print("  %6d bytes  refused: %s" % (size, e))
            break
        accepted = size
        print("  %6d bytes  ok" % size)
        try:
            os.unlink(var_path(name))
        except OSError:
            print("          left %s behind, delete it by hand" % name)

    print()
    if accepted == 0:
        print("verdict: the firmware refuses even a throwaway variable.")
        print("         NVRAM writes are blocked outright, so nothing here can work.")
        print("         Look for a key-management lock in the firmware setup menu.")
    elif refused is None:
        print("verdict: plain NVRAM writes work, at least up to %d bytes." % accepted)
        print("         If db/KEK are still refused, the firmware is blocking the")
        print("         Secure Boot variables themselves: clear or restore the keys")
        print("         in firmware setup (AMI: Key Management, or Custom mode).")
    else:
        print("verdict: writes work up to %d bytes, then fail at %d." % (accepted, refused[0]))
        print("         A Secure Boot database is bigger than that, so this firmware")
        print("         cannot hold one through efivarfs; use its own key menu.")
    return 0


def cmd_backup(args):
    attrs, data = read_var(VAR_DB)
    if attrs is None:
        print("db does not exist, nothing to back up")
        return 0
    path = backup_var(VAR_DB, attrs, data)
    print(path)
    return 0


def cmd_restore(args):
    with open(args.file, "rb") as f:
        raw = f.read()
    if len(raw) < 4:
        raise Fail("%s is too short to be a variable backup" % args.file)
    attrs = struct.unpack("<I", raw[:4])[0]
    path = commit(IMAGE_SECURITY_DB, VAR_DB, attrs, raw[4:], args.kek_key, args.kek_cert)
    if path:
        print("restored from %s (previous state saved to %s)" % (args.file, path))
    return 0


def main(argv):
    p = argparse.ArgumentParser(description="UEFI db variable editor")
    p.add_argument("--kek-key", help="KEK private key, needed when SetupMode=0")
    p.add_argument("--kek-cert", help="KEK certificate matching --kek-key")
    p.add_argument("--dry-run", action="store_true", help="print the plan, write nothing")
    sub = p.add_subparsers(dest="cmd", required=True)

    s = sub.add_parser("list", help="print every entry in db")
    s.set_defaults(func=cmd_list)

    s = sub.add_parser("enroll", help="add a certificate to db if absent")
    s.add_argument("cert", help="PEM or DER certificate")
    s.set_defaults(func=cmd_enroll)

    s = sub.add_parser("drop", help="remove entries by subject substring or fingerprint")
    s.add_argument("--subject", action="append", default=[], help="case-insensitive substring")
    s.add_argument("--fingerprint", action="append", default=[], help="sha256 of the DER blob")
    s.set_defaults(func=cmd_drop)

    s = sub.add_parser("factory", help="install the firmware's own PK/KEK/dbx (needs SetupMode=1)")
    s.set_defaults(func=cmd_factory)

    s = sub.add_parser("probe", help="write throwaway variables to see what the firmware accepts")
    s.set_defaults(func=cmd_probe)

    s = sub.add_parser("esl", help="build an EFI signature list (db/dbx file) from files")
    s.add_argument("--sha256", nargs="+", metavar="FILE", help="hash these files into EFI_CERT_SHA256 entries")
    s.add_argument("--x509", nargs="+", metavar="CERT", help="embed these certificates as EFI_CERT_X509 entries")
    s.add_argument("-o", "--out", help="destination file, e.g. keys/db.dbx")
    s.add_argument("--base", help="prepend an existing list: dbDefault, or a .dbx/.esl file")
    s.add_argument("--owner", metavar="GUID", help="owner GUID of the new entries (default: all zero)")
    s.set_defaults(func=cmd_esl)

    s = sub.add_parser("dump", help="write a variable's own signature list to a file")
    s.add_argument("--var", default="dbxDefault", help="db, dbx, KEK, PK, dbDefault, dbxDefault, ...")
    s.add_argument("-o", "--out", help="destination file")
    s.set_defaults(func=cmd_dump)

    s = sub.add_parser("backup", help="copy db to %s" % BACKUP_DIR)
    s.set_defaults(func=cmd_backup)

    s = sub.add_parser("restore", help="write a backup back to db")
    s.add_argument("file")
    s.set_defaults(func=cmd_restore)

    args = p.parse_args(argv)
    try:
        return args.func(args)
    except Fail as e:
        print("efidb: %s" % e, file=sys.stderr)
        return 1
    except OSError as e:
        # 读变量、备份目录权限这类失败给一行结论，不要把 traceback 甩给用户。
        print("efidb: %s: %s" % (e.filename or "I/O error", e.strerror), file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
