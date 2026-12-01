#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 PlatypuxOS contributors
#
# efidb.py 的宿主机自测：用一个临时 efivars 目录顶替真实固件变量，
# 覆盖解析、按 subject 删、按指纹删、同表不同长度的拆分、重复 enroll
# 的幂等、备份与还原、以及 SetupMode=0 缺 KEK 时的拒绝。

set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

DB_FILE="$TMP/db-var"
GUID_DB=d719b2cb-3d3a-4596-a3bc-dad00e67656f
GUID_GLOBAL=8be4df61-93ca-11d2-aa0d-00e098032b8c

mkdir -p "$TMP/efivars" "$TMP/backup"
export EFIDB_EFIVARS="$TMP/efivars"
export EFIDB_BACKUP="$TMP/backup"
DB_FILE="$EFIDB_EFIVARS/db-$GUID_DB"
SETUP_FILE="$EFIDB_EFIVARS/SetupMode-$GUID_GLOBAL"

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

set_setup() {
    python3 - "$SETUP_FILE" "$1" <<'PY'
import struct, sys
open(sys.argv[1], "wb").write(struct.pack("<I", 0x6) + bytes([int(sys.argv[2])]))
PY
}

# 造一条只含单张 X509 的签名表，当作固件的 *Default 变量。
make_default() {
    python3 - "$EFIDB_EFIVARS/$1" "$2" <<'PY'
import struct, sys, uuid
x509 = uuid.UUID("a5c059a1-94e4-4aa7-87b5-ab155c2bf072")
data = open(sys.argv[2], "rb").read()
blob = x509.bytes_le + struct.pack("<III", 28 + 16 + len(data), 0, 16 + len(data))
blob += uuid.UUID(int=0).bytes_le + data
open(sys.argv[1], "wb").write(struct.pack("<I", 0x06) + blob)
PY
}

# 两张长度不同的证书：一条扮演旧的 PlatypuxBoot，一条扮演无关的第三方。
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -sha256 \
    -keyout "$TMP/old.key" -out "$TMP/old.crt" \
    -subj "/CN=PlatypuxBoot Image Signing Key" >/dev/null 2>&1
openssl x509 -in "$TMP/old.crt" -outform DER -out "$TMP/old.der"
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -sha256 \
    -keyout "$TMP/other.key" -out "$TMP/other.crt" \
    -subj "/CN=Some Other Vendor Key" >/dev/null 2>&1
openssl x509 -in "$TMP/other.crt" -outform DER -out "$TMP/other.der"

# 造 db：X509 表里放两条不等长证书（验证拆分），SHA-256 表里放两条哈希。
python3 - "$DB_FILE" "$TMP/old.der" "$TMP/other.der" <<'PY'
import struct, sys, uuid
x509 = uuid.UUID("a5c059a1-94e4-4aa7-87b5-ab155c2bf072")
sha = uuid.UUID("c1c41626-504c-4092-aca9-41f936934328")
old = open(sys.argv[2], "rb").read()
other = open(sys.argv[3], "rb").read()

def one(t, data):
    return t.bytes_le + struct.pack("<III", 28 + 16 + len(data), 0, 16 + len(data)) \
        + uuid.UUID(int=0).bytes_le + data

def many(t, items):
    size = 28 + sum(16 + len(i) for i in items)
    out = t.bytes_le + struct.pack("<III", size, 0, 16 + len(items[0]))
    for i in items:
        out += uuid.UUID(int=0).bytes_le + i
    return out

blob = one(x509, old) + one(x509, other) + many(sha, [b"\x11" * 32, b"\x22" * 32])
open(sys.argv[1], "wb").write(struct.pack("<I", 0x27) + blob)
PY

# SetupMode=1：模拟固件里还没有 PK 的机器。
python3 - "$SETUP_FILE" <<'PY'
import struct, sys
open(sys.argv[1], "wb").write(struct.pack("<I", 0x6) + b"\x01")
PY

echo "== list"
"$ROOT/tools/efidb.py" list | tee "$TMP/before.txt" | sed 's/^/  /'
grep -q "PlatypuxBoot" "$TMP/before.txt" || fail "old certificate not in the fixture"
grep -q "Some Other Vendor" "$TMP/before.txt" || fail "third-party certificate missing"

echo "== drop by subject"
"$ROOT/tools/efidb.py" drop --subject platypuxboot | sed 's/^/  /'
"$ROOT/tools/efidb.py" list >"$TMP/after-drop.txt"
grep -q "PlatypuxBoot" "$TMP/after-drop.txt" && fail "old certificate survived drop"
grep -q "Some Other Vendor" "$TMP/after-drop.txt" || fail "unrelated x509 entry was lost"
grep -q "hash 11111111" "$TMP/after-drop.txt" || fail "unrelated sha256 entries were lost"
backup=$(ls "$TMP"/backup/db-*.bin | head -1)
[ -f "$backup" ] || fail "no backup written"

echo "== drop by fingerprint"
"$ROOT/tools/efidb.py" drop --fingerprint "$(sha256sum "$TMP/other.der" | cut -d' ' -f1)" |
    sed 's/^/  /'
"$ROOT/tools/efidb.py" list >"$TMP/after-fp.txt"
grep -q "Some Other Vendor" "$TMP/after-fp.txt" && fail "fingerprint drop did not remove the entry"

echo "== drop is idempotent when nothing matches"
"$ROOT/tools/efidb.py" drop --subject platypuxboot | grep -q "nothing to drop" ||
    fail "second drop should report nothing to do"

echo "== enroll a new certificate"
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -sha256 \
    -keyout "$TMP/new.key" -out "$TMP/new.crt" \
    -subj "/CN=Platypux Image Signing Key" >/dev/null 2>&1
"$ROOT/tools/efidb.py" enroll "$TMP/new.crt" | sed 's/^/  /'
"$ROOT/tools/efidb.py" list >"$TMP/after-enroll.txt"
grep -q "CN=Platypux Image Signing Key" "$TMP/after-enroll.txt" || fail "new cert missing"
grep -q "hash 11111111" "$TMP/after-enroll.txt" || fail "enroll dropped unrelated entries"

echo "== enroll twice must not duplicate"
"$ROOT/tools/efidb.py" enroll "$TMP/new.crt" | grep -q "already enrolled" ||
    fail "second enroll should be a no-op"
count=$(grep -c "CN=Platypux Image Signing Key" "$TMP/after-enroll.txt")
[ "$count" = 1 ] || fail "certificate enrolled $count times"

echo "== restore"
"$ROOT/tools/efidb.py" restore "$backup" | sed 's/^/  /'
"$ROOT/tools/efidb.py" list >"$TMP/after-restore.txt"
# 比的是 drop 之前的样子。比 after-drop 只能证明 restore 没写坏东西，
# 证明不了备份里存的是旧内容——备份存成新数据时这条断言照样通过。
# 头一行带属性位，SetupMode 里写会去掉 TIME_AUTH，所以只比条目。
tail -n +2 "$TMP/before.txt" >"$TMP/before.entries"
tail -n +2 "$TMP/after-restore.txt" >"$TMP/after.entries"
diff -u "$TMP/before.entries" "$TMP/after.entries" >/dev/null ||
    fail "restore did not bring the entries back to their pre-drop state"
if ! python3 - "$backup" "$DB_FILE" <<'PY'
import sys
a = open(sys.argv[1], "rb").read()[4:]
b = open(sys.argv[2], "rb").read()[4:]
sys.exit(0 if a == b else 1)
PY
then
    fail "restored payload differs from the backup"
fi

echo "== SetupMode=0 without KEK must be refused"
python3 - "$SETUP_FILE" <<'PY'
import struct, sys
open(sys.argv[1], "wb").write(struct.pack("<I", 0x6) + b"\x00")
PY
# 用一张 db 里现在没有的证书：restore 已经把状态退回 drop 之前，
# 拿 old.crt 去 enroll 只会命中 "already enrolled"，走不到写 db 那一步。
if "$ROOT/tools/efidb.py" enroll "$TMP/new.crt" 2>"$TMP/err.txt"; then
    fail "enroll must fail when SetupMode=0 and no KEK is given"
fi
grep -q "KEK" "$TMP/err.txt" || fail "error message should mention the KEK requirement"

echo "== db missing on a setup-mode machine is normal, not an error"
rm -f "$DB_FILE"
set_setup 1
"$ROOT/tools/efidb.py" list | grep -q "does not exist" ||
    fail "list should report a missing db instead of failing"
"$ROOT/tools/efidb.py" drop --subject platypuxboot | grep -q "nothing to drop" ||
    fail "drop on a missing db should be a no-op"
"$ROOT/tools/efidb.py" backup | grep -q "nothing to back up" ||
    fail "backup on a missing db should say there is nothing to save"
"$ROOT/tools/efidb.py" enroll "$TMP/new.crt" | sed 's/^/  /'
[ -f "$DB_FILE" ] || fail "enroll did not create the db variable"
"$ROOT/tools/efidb.py" list | grep -q "CN=Platypux Image Signing Key" ||
    fail "certificate missing from the freshly created db"

echo "== a fresh db starts from the firmware's dbDefault"
rm -f "$DB_FILE"
make_default "dbDefault-$GUID_GLOBAL" "$TMP/other.der"
"$ROOT/tools/efidb.py" enroll "$TMP/new.crt" | sed 's/^/  /'
"$ROOT/tools/efidb.py" list >"$TMP/seeded.txt"
grep -q "Some Other Vendor" "$TMP/seeded.txt" ||
    fail "factory certificates from dbDefault were dropped"
grep -q "CN=Platypux Image Signing Key" "$TMP/seeded.txt" ||
    fail "certificate missing after seeding from dbDefault"

echo "== db missing while SetupMode=0 is an error the user can act on"
rm -f "$DB_FILE"
set_setup 0
if "$ROOT/tools/efidb.py" list 2>"$TMP/err.txt"; then
    fail "list must fail when SetupMode=0 and the db is missing"
fi
grep -q "SetupMode=0" "$TMP/err.txt" || fail "error should name SetupMode=0"
set_setup 1

echo "== factory installs the firmware's own PK/KEK/dbx"
make_default "PKDefault-$GUID_GLOBAL" "$TMP/old.der"
make_default "KEKDefault-$GUID_GLOBAL" "$TMP/other.der"
make_default "dbxDefault-$GUID_GLOBAL" "$TMP/old.der"
"$ROOT/tools/efidb.py" factory | sed 's/^/  /'
for v in "PK-$GUID_GLOBAL" "KEK-$GUID_GLOBAL" "dbx-$GUID_DB"; do
    [ -f "$EFIDB_EFIVARS/$v" ] || fail "$v was not installed"
done
# 载荷要跟固件的默认值逐字节一致，不能多写或少写。
if ! python3 - "$EFIDB_EFIVARS" "$GUID_GLOBAL" "$GUID_DB" <<'PY'
import sys
d = sys.argv[1]
global_guid = sys.argv[2]
pairs = [("PK", sys.argv[2]), ("KEK", sys.argv[2]), ("dbx", sys.argv[3])]
for name, guid in pairs:
    a = open("%s/%s-%s" % (d, name, guid), "rb").read()[4:]
    b = open("%s/%sDefault-%s" % (d, name, global_guid), "rb").read()[4:]
    if a != b:
        print("%s payload differs from %sDefault" % (name, name))
        sys.exit(1)
PY
then
    fail "factory did not copy the default payload verbatim"
fi

echo "== factory is idempotent"
"$ROOT/tools/efidb.py" factory >"$TMP/factory2.txt"
grep -q "nothing to do" "$TMP/factory2.txt" || fail "second factory run should be a no-op"

echo "== factory is refused once the firmware left setup mode"
set_setup 0
if "$ROOT/tools/efidb.py" factory 2>"$TMP/err.txt"; then
    fail "factory must refuse when SetupMode=0"
fi
grep -q "setup mode" "$TMP/err.txt" || fail "error should explain that setup mode is required"
set_setup 1

echo "== a firmware that only accepts authenticated writes"
# 真机（AMI）上裸写 db 会回 EFI_INVALID_PARAMETER，补个信封就能过。这里把
# write_var/sign_variable 换成假的，专门验这条重试路径和"没有密钥时照样报错"。
python3 - "$ROOT/tools/efidb.py" <<'PY'
import importlib.util, sys

spec = importlib.util.spec_from_file_location("efidb", sys.argv[1])
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)

calls = []

def fake_read(name):
    if name == m.VAR_SETUP_MODE:
        return 0x6, b"\x01"
    return None, b""

def fake_write(name, attrs, data):
    calls.append((attrs, data))
    if not attrs & m.ATTR_TIME_AUTH:
        raise m.Fail("cannot write %s: Invalid argument (fake firmware)" % name)

def fake_sign(guid, name, attrs, data, key, cert):
    assert attrs & m.ATTR_TIME_AUTH, "envelope must be signed with the auth bit set"
    return b"ENVELOPE"

m.read_var = fake_read
m.write_var = fake_write
m.sign_variable = fake_sign
m.backup_var = lambda *a: "/dev/null"
m.own_signing_key = lambda: ("/k", "/c")

m.commit(m.IMAGE_SECURITY_DB, m.VAR_DB, m.DB_ATTRS, b"payload", None, None)
if len(calls) != 2:
    sys.exit("expected a plain write then an authenticated retry, got %d" % len(calls))
if calls[0][0] != m.DB_ATTRS or calls[0][1] != b"payload":
    sys.exit("the first attempt should be a plain write of the payload")
if not calls[1][0] & m.ATTR_TIME_AUTH or calls[1][1] != b"ENVELOPEpayload":
    sys.exit("the retry should prepend an authentication descriptor")

# 没有密钥可签时不能悄悄咽掉错误。
m.own_signing_key = lambda: None
try:
    m.commit(m.IMAGE_SECURITY_DB, m.VAR_DB, m.DB_ATTRS, b"payload", None, None)
except m.Fail:
    pass
else:
    sys.exit("a failed plain write without any key must not be reported as success")
PY

echo "== probe writes a throwaway variable and cleans it up"
"$ROOT/tools/efidb.py" probe >"$TMP/probe.txt"
grep -q "verdict: plain NVRAM writes work" "$TMP/probe.txt" ||
    fail "probe should report that plain writes work in a temp efivars"
if ls "$EFIDB_EFIVARS" | grep -q PlatypuxProbe; then
    fail "probe left its throwaway variable behind"
fi

echo "== esl builds an EFI signature list the firmware would accept"
printf 'payload-a' >"$TMP/a.bin"
printf 'payload-b' >"$TMP/b.bin"
"$ROOT/tools/efidb.py" esl --sha256 "$TMP/a.bin" "$TMP/b.bin" -o "$TMP/ours.dbx" \
    >"$TMP/esl.txt" || fail "esl --sha256 failed"
sed 's/^/  /' "$TMP/esl.txt"
grep -q "EFI Signature List, SHA256, total size: 124 bytes" "$TMP/esl.txt" ||
    fail "esl should report 28 + 2*48 bytes of SHA256 list"
python3 - "$TMP/ours.dbx" "$TMP/a.bin" "$TMP/b.bin" <<'PY' || fail "esl --sha256 wrote the wrong bytes"
import hashlib, struct, sys, uuid
blob = open(sys.argv[1], "rb").read()
if len(blob) != 124:
    sys.exit("expected 124 bytes, got %d" % len(blob))
if uuid.UUID(bytes_le=blob[0:16]) != uuid.UUID("c1c41626-504c-4092-aca9-41f936934328"):
    sys.exit("the list is not EFI_CERT_SHA256")
size, hsz, ssz = struct.unpack("<III", blob[16:28])
if (size, hsz, ssz) != (124, 0, 48):
    sys.exit("header is %r, expected (124, 0, 48)" % ((size, hsz, ssz),))
for i, path in enumerate(sys.argv[2:]):
    ent = blob[28 + i * 48 : 28 + (i + 1) * 48]
    if ent[16:] != hashlib.sha256(open(path, "rb").read()).digest():
        sys.exit("entry %d does not hash %s" % (i, path))
PY

echo "== esl embeds a certificate and can start from a base variable"
"$ROOT/tools/efidb.py" esl --base dbxDefault --x509 "$TMP/new.crt" -o "$TMP/mixed.dbx" \
    >"$TMP/mixed.txt" || fail "esl --base failed"
sed 's/^/  /' "$TMP/mixed.txt"
python3 - "$TMP/mixed.dbx" <<'PY' || fail "esl --base did not keep the base entries"
import struct, sys, uuid
blob = open(sys.argv[1], "rb").read()
off = 0
kinds = []
while off < len(blob):
    t = uuid.UUID(bytes_le=blob[off : off + 16])
    size, _, _ = struct.unpack("<III", blob[off + 16 : off + 28])
    kinds.append(str(t))
    off += size
if off != len(blob):
    sys.exit("lists do not tile the file")
# dbxDefault 里有一张 X509，加上我们这张，应该正好两张。
if kinds.count("a5c059a1-94e4-4aa7-87b5-ab155c2bf072") != 2:
    sys.exit("expected the base certificate plus ours, got %r" % (kinds,))
PY

echo "== esl refuses to build an empty list"
if "$ROOT/tools/efidb.py" esl -o "$TMP/none.dbx" 2>"$TMP/err.txt"; then
    fail "esl without --sha256/--x509 must fail"
fi
grep -q "sha256" "$TMP/err.txt" || fail "the error should say what to pass"

echo "== dump writes the variable payload back out byte for byte"
"$ROOT/tools/efidb.py" dump --var dbxDefault -o "$TMP/dbx.bin" >"$TMP/dump.txt" ||
    fail "dump failed"
sed 's/^/  /' "$TMP/dump.txt"
tail -c +5 "$EFIDB_EFIVARS/dbxDefault-$GUID_GLOBAL" >"$TMP/dbx.want"
cmp -s "$TMP/dbx.bin" "$TMP/dbx.want" || fail "dump did not reproduce dbxDefault"

echo "efidb selftest: ok"
