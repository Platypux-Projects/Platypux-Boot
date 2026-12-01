#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 PlatypuxOS contributors
#
# `sign.sh install` 与 `sign.sh remove` 的端到端自测。不需要 root，也不碰本机固件：
# ESP 和 efivars 都指向临时目录，用 EFIDB_EFIVARS 把 efidb.py 也带过去，
# efibootmgr 换成了一份假实现（见下面的 fake_bin）。
#
# 覆盖：文件安装、旧 PlatypuxBoot 退休、db 里旧证书的删除与新证书的 enroll、
# 重复执行、--no-enroll/--no-drop、legacy 启动、SetupMode=0 缺 KEK 时必须失败；
# 以及卸载侧的目录退休、启动项清理、--keep-files/--keep-cert/--purge、
# 密钥丢失时按主题兜底。

set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

KEYS=$TMP/keys
ESP=$TMP/esp
EFIDB_EFIVARS=$TMP/efivars
EFIDB_BACKUP=$TMP/backup
export EFIDB_EFIVARS EFIDB_BACKUP

GUID_DB=d719b2cb-3d3a-4596-a3bc-dad00e67656f
GUID_GLOBAL=8be4df61-93ca-11d2-aa0d-00e098032b8c
SETUP_FILE=$EFIDB_EFIVARS/SetupMode-$GUID_GLOBAL

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

skip() {
    echo "SKIP: $*"
    exit 0
}

command -v sbsign >/dev/null 2>&1 || skip "sbsign not installed (sbsigntools)"
[ -f "$ROOT/build-x86/BOOTX64.EFI" ] || skip "build-x86/BOOTX64.EFI missing, run make first"

# 假 efibootmgr：只记录动作，绝不碰真固件。--boot-entry 会 -c 新建、-b -a
# 激活、-o 重排 BootOrder，这三种都得能应答，否则测不到幂等性。
FAKEBIN=$TMP/bin
export EFIBOOTMGR_LOG=$TMP/efibootmgr.log
export EFIBOOTMGR_STATE=$TMP/efibootmgr.order
mkdir -p "$FAKEBIN"
cat >"$FAKEBIN/efibootmgr" <<'EOF'
#!/bin/sh
log=${EFIBOOTMGR_LOG:?}
order=$(cat "${EFIBOOTMGR_STATE:-/dev/null}" 2>/dev/null) || order=
[ -n "$order" ] || order=0003,0042,0043

list() {
    echo "BootCurrent: 0003"
    echo "Timeout: 2 seconds"
    echo "BootOrder: $order"
    echo "Boot0003* Fedora	HD(1,GPT,11111111-2222-3333-4444-555555555555,0x800,0x100000)/\EFI\FEDORA\SHIMX64.EFI"
    if [ "${EFIBOOTMGR_BARE:-0}" != 1 ]; then
        echo "Boot0042* Platypux	HD(1,GPT,11111111-2222-3333-4444-555555555555,0x800,0x100000)/\EFI\Platypux\BOOTX64.EFI"
    fi
    echo "Boot0043* PlatypuxBoot	HD(1,GPT,11111111-2222-3333-4444-555555555555,0x800,0x100000)/\EFI\PlatypuxBoot\BOOTX64.EFI"
}

case ${1:-} in
"")
    list
    ;;
-v)
    list
    ;;
-c)
    echo "$*" >>"$log"
    # 真 efibootmgr 建完会把整个表回打一遍，新项带 "*"。
    echo "Boot0044* Platypux	HD(1,GPT,11111111-2222-3333-4444-555555555555,0x800,0x100000)/\EFI\Platypux\BOOTX64.EFI"
    echo "$order,0044" >"$EFIBOOTMGR_STATE"
    ;;
-b)
    if [ "${3:-}" = "-B" ]; then
        echo "delete $2" >>"$log"
    else
        echo "$*" >>"$log"
        echo "Boot$2* Platypux"
    fi
    ;;
-o)
    echo "$*" >>"$log"
    echo "$2" >"$EFIBOOTMGR_STATE"
    echo "BootOrder: $2"
    ;;
*)
    echo "$*" >>"$log"
    echo "fake efibootmgr: unsupported $*" >&2
    exit 1
    ;;
esac
EOF
chmod +x "$FAKEBIN/efibootmgr"
PATH=$FAKEBIN:$PATH
export PATH

install_tree() {
    mkdir -p "$ESP/EFI/PlatypuxBoot" "$ESP/EFI/BOOT" "$EFIDB_EFIVARS" "$EFIDB_BACKUP"
    printf 'old platypuxboot\n' >"$ESP/EFI/PlatypuxBoot/BOOTX64.EFI"
}

# 造一份 db：一条旧 PlatypuxBoot 证书 + 一条无关证书 + 一条 sha256。
fixture_db() {
    openssl req -x509 -newkey rsa:2048 -nodes -days 1 -sha256 \
        -keyout "$TMP/old.key" -out "$TMP/old.crt" \
        -subj "/CN=PlatypuxBoot Image Signing Key" >/dev/null 2>&1
    openssl req -x509 -newkey rsa:2048 -nodes -days 1 -sha256 \
        -keyout "$TMP/vendor.key" -out "$TMP/vendor.crt" \
        -subj "/CN=Unrelated Vendor Key" >/dev/null 2>&1
    python3 - "$EFIDB_EFIVARS/db-$GUID_DB" "$TMP/old.crt" "$TMP/vendor.crt" <<'PY'
import struct, subprocess, sys, uuid
x509 = uuid.UUID("a5c059a1-94e4-4aa7-87b5-ab155c2bf072")
sha = uuid.UUID("c1c41626-504c-4092-aca9-41f936934328")

def der(path):
    return subprocess.run(
        ["openssl", "x509", "-in", path, "-outform", "DER"],
        check=True, capture_output=True,
    ).stdout

def one(t, data):
    return (t.bytes_le + struct.pack("<III", 28 + 16 + len(data), 0, 16 + len(data))
            + uuid.UUID(int=0).bytes_le + data)

def many(t, items):
    size = 28 + sum(16 + len(i) for i in items)
    out = t.bytes_le + struct.pack("<III", size, 0, 16 + len(items[0]))
    for i in items:
        out += uuid.UUID(int=0).bytes_le + i
    return out

blob = one(x509, der(sys.argv[2])) + one(x509, der(sys.argv[3])) + many(sha, [b"\x44" * 32])
open(sys.argv[1], "wb").write(struct.pack("<I", 0x27) + blob)
PY
    python3 - "$SETUP_FILE" <<'PY'
import struct, sys
open(sys.argv[1], "wb").write(struct.pack("<I", 0x6) + b"\x01")
PY
    # SecureBoot 也摆成“开着”，卸载时应该提醒证书没了之后旧文件不再被接受。
    python3 - "$EFIDB_EFIVARS/SecureBoot-$GUID_GLOBAL" <<'PY'
import struct, sys
open(sys.argv[1], "wb").write(struct.pack("<I", 0x6) + b"\x01")
PY
}

set_setup_mode() {
    python3 - "$SETUP_FILE" "$1" <<'PY'
import struct, sys
open(sys.argv[1], "wb").write(struct.pack("<I", 0x6) + bytes([int(sys.argv[2])]))
PY
}

run_install() {
    KEYS=$KEYS ESP=$ESP PATH=$PATH "$ROOT/tools/sign.sh" install "$@"
}

run_remove() {
    KEYS=$KEYS ESP=$ESP PATH=$PATH "$ROOT/tools/sign.sh" remove "$@"
}

db_list() {
    "$ROOT/tools/efidb.py" list
}

KEYS=$KEYS "$ROOT/tools/sign.sh" init >/dev/null
install_tree
fixture_db

echo "== install"
run_install | sed 's/^/  /'

[ -f "$ESP/EFI/Platypux/BOOTX64.EFI" ] || fail "BOOTX64.EFI not installed"
[ -d "$ESP/EFI/PlatypuxBoot" ] && fail "old PlatypuxBoot directory still present"
backup_dir=$(ls -d "$ESP"/EFI/.platypux-backup-* 2>/dev/null | head -1)
[ -n "$backup_dir" ] || fail "old directory was deleted instead of being retired"
[ -f "$backup_dir/PlatypuxBoot/BOOTX64.EFI" ] || fail "backup does not contain the old file"

db=$("$ROOT/tools/efidb.py" list)
printf '%s\n' "$db" | grep -q "PlatypuxBoot" && fail "old certificate still in db"
printf '%s\n' "$db" | grep -q "Unrelated Vendor" || fail "unrelated certificate was dropped"
# efidb list 打的是指纹前 16 位，与 sign.sh 的日志对得上。
fp16=$(grep -v '^#' "$KEYS/trusted.sha256" | head -1 | cut -d' ' -f1 | cut -c1-16)
printf '%s\n' "$db" | grep -q "$fp16" || fail "new signing certificate not enrolled"

echo "== second run is a no-op"
before=$(ls "$EFIDB_BACKUP" | wc -l)
run_install >"$TMP/second.log"
[ "$(ls "$EFIDB_BACKUP" | wc -l)" = "$before" ] || fail "second run wrote the db again"
grep -q "already enrolled" "$TMP/second.log" || fail "second enroll should report already enrolled"
grep -q "nothing to remove" "$TMP/second.log" || fail "second run should find nothing to retire"

echo "== --no-enroll --no-drop leaves the db alone"
cp "$EFIDB_EFIVARS/db-$GUID_DB" "$TMP/db.snapshot"
run_install --no-enroll --no-drop >/dev/null
cmp -s "$TMP/db.snapshot" "$EFIDB_EFIVARS/db-$GUID_DB" || fail "db changed despite --no-enroll --no-drop"

echo "== legacy boot skips the firmware variables"
EFIDB_EFIVARS=$TMP/nonexistent run_install >"$TMP/legacy.log"
grep -q "skip:" "$TMP/legacy.log" || fail "legacy boot should print a skip line"

echo "== SetupMode=0 without KEK fails after the files are installed"
export EFIDB_EFIVARS
# 先把 db 恢复成“还有旧证书”的状态，否则 drop 无事可做、不会触发写入，
# 这条用例就测不到失败的传播。
fixture_db
set_setup_mode 0
rm -rf "$ESP/EFI/Platypux"
if run_install >"$TMP/nokek.log" 2>&1; then
    fail "install must fail when the db cannot be written"
fi
grep -q "KEK" "$TMP/nokek.log" || fail "failure should mention the KEK requirement"
[ -f "$ESP/EFI/Platypux/BOOTX64.EFI" ] || fail "EFI files should still be installed"

echo "== dry run writes nothing"
rm -rf "$ESP" "$TMP/db.snapshot"
install_tree
cp "$EFIDB_EFIVARS/db-$GUID_DB" "$TMP/db.snapshot"
set_setup_mode 1
run_install --dry-run >"$TMP/dry.log"
[ -d "$ESP/EFI/PlatypuxBoot" ] || fail "dry run moved the old directory"
[ -f "$ESP/EFI/Platypux/BOOTX64.EFI" ] && fail "dry run installed files"
cmp -s "$TMP/db.snapshot" "$EFIDB_EFIVARS/db-$GUID_DB" || fail "dry run wrote the db"

echo "== --boot-entry reuses the entry that already points here"
# 自测的 ESP 是临时目录，映射不到块设备，直接告诉脚本 disk/part。
export EFI_DISK=/dev/sdz EFI_PART=1
rm -f "$EFIBOOTMGR_LOG"
echo 0003,0042,0043 >"$EFIBOOTMGR_STATE"
run_install --boot-entry >"$TMP/boot.log"
grep -q "reuse  Boot0042" "$TMP/boot.log" || fail "existing boot entry was not reused"
grep -qx -- "-b 0042 -a" "$EFIBOOTMGR_LOG" || fail "existing entry was not re-activated"
grep -qx -- "-o 0042,0003,0043" "$EFIBOOTMGR_LOG" ||
    fail "BootOrder should keep the other entries and put Platypux first"
if grep -q "^-c " "$EFIBOOTMGR_LOG"; then
    fail "a second boot entry was created even though one already existed"
fi

echo "== --boot-entry creates one when nothing points here"
rm -f "$EFIBOOTMGR_LOG"
echo 0003,0043 >"$EFIBOOTMGR_STATE"
EFIBOOTMGR_BARE=1 run_install --boot-entry >"$TMP/boot2.log"
grep -q "^-c -d /dev/sdz -p 1 -L Platypux" "$EFIBOOTMGR_LOG" ||
    fail "no boot entry was created"
grep -q "^-o 0044,0003,0043" "$EFIBOOTMGR_LOG" ||
    fail "the new entry should go to the front of BootOrder"

echo "== remove"
run_install >/dev/null
rm -f "$EFIBOOTMGR_LOG"
run_remove | sed 's/^/  /'
if [ -d "$ESP/EFI/Platypux" ]; then
    fail "install directory survived remove"
fi
removed=$(ls -d "$ESP"/EFI/.platypux-removed-* 2>/dev/null | head -1)
[ -n "$removed" ] || fail "files were deleted instead of being retired"
[ -f "$removed/Platypux/BOOTX64.EFI" ] || fail "retired directory is empty"
grep -q "delete 0042" "$EFIBOOTMGR_LOG" || fail "boot entry for EFI/Platypux was not deleted"
if grep -q "delete 0043" "$EFIBOOTMGR_LOG"; then
    fail "boot entry for EFI/PlatypuxBoot was deleted too"
fi
db=$(db_list)
if printf '%s\n' "$db" | grep -q "Platypux"; then
    fail "signing certificate still in db"
fi
printf '%s\n' "$db" | grep -q "Unrelated Vendor" || fail "remove dropped an unrelated certificate"

echo "== remove --keep-cert leaves the db alone"
run_install >/dev/null
cp "$EFIDB_EFIVARS/db-$GUID_DB" "$TMP/db.snapshot"
run_remove --keep-cert >/dev/null
if [ -d "$ESP/EFI/Platypux" ]; then
    fail "--keep-cert left the files"
fi
cmp -s "$TMP/db.snapshot" "$EFIDB_EFIVARS/db-$GUID_DB" || fail "--keep-cert touched the db"

echo "== remove --keep-files leaves the ESP alone but warns"
run_install >/dev/null
rm -f "$EFIBOOTMGR_LOG"
run_remove --keep-files >"$TMP/keepfiles.log"
[ -f "$ESP/EFI/Platypux/BOOTX64.EFI" ] || fail "--keep-files removed the files"
db=$(db_list)
if printf '%s\n' "$db" | grep -q "Platypux"; then
    fail "--keep-files left the certificate in db"
fi
grep -q "Secure Boot is on" "$TMP/keepfiles.log" || fail "should warn about the removed certificate"
if [ -f "$EFIBOOTMGR_LOG" ]; then
    fail "--keep-files deleted the boot entry of a still-installed copy"
fi

echo "== remove --purge leaves no copy behind"
run_install >/dev/null
before=$(ls -d "$ESP"/EFI/.platypux-removed-* 2>/dev/null | wc -l)
run_remove --purge >/dev/null
if [ -d "$ESP/EFI/Platypux" ]; then
    fail "--purge left the directory"
fi
after=$(ls -d "$ESP"/EFI/.platypux-removed-* 2>/dev/null | wc -l)
[ "$before" = "$after" ] || fail "--purge created a retired copy"

echo "== remove --dry-run writes nothing"
run_install >/dev/null
cp "$EFIDB_EFIVARS/db-$GUID_DB" "$TMP/db.snapshot"
rm -f "$EFIBOOTMGR_LOG"
run_remove --dry-run >/dev/null
[ -f "$ESP/EFI/Platypux/BOOTX64.EFI" ] || fail "dry run removed the files"
cmp -s "$TMP/db.snapshot" "$EFIDB_EFIVARS/db-$GUID_DB" || fail "dry run wrote the db"
if [ -f "$EFIBOOTMGR_LOG" ]; then
    fail "dry run touched the boot entries"
fi

echo "== remove still works without keys/db.crt"
run_install >/dev/null
mv "$KEYS/db.crt" "$TMP/db.crt.hidden"
run_remove >"$TMP/nokeys.log"
mv "$TMP/db.crt.hidden" "$KEYS/db.crt"
grep -q "CN=Platypux" "$TMP/nokeys.log" ||
    fail "subject fallback did not find the certificate"
db=$(db_list)
if printf '%s\n' "$db" | grep -q "Platypux"; then
    fail "certificate survived removal without keys"
fi

echo "== remove on a machine with nothing installed"
run_remove >"$TMP/empty.log"
grep -q "nothing to remove" "$TMP/empty.log" || fail "should report nothing to remove"
grep -q "nothing to drop" "$TMP/empty.log" || fail "should report nothing to drop"

echo "== remove fails loudly when the db cannot be written"
run_install >/dev/null
set_setup_mode 0
if run_remove >"$TMP/rm-nokek.log" 2>&1; then
    fail "remove must fail when the db cannot be written"
fi
grep -q "KEK" "$TMP/rm-nokek.log" || fail "failure should mention the KEK requirement"
grep -q "already gone" "$TMP/rm-nokek.log" ||
    fail "failure should say the files are already gone"
if [ -d "$ESP/EFI/Platypux" ]; then
    fail "files should be retired before the db write is attempted"
fi

echo "== install onto a machine whose db does not exist at all"
# 清过密钥的主板：SetupMode=1，PK/KEK/db/dbx 全空。drop 必须当成无事可做，
# enroll 要现场建出 db，而不是让整个安装在这里断掉。
set_setup_mode 1
rm -f "$EFIDB_EFIVARS/db-$GUID_DB"
if ! run_install >"$TMP/fresh.log" 2>&1; then
    sed 's/^/  /' "$TMP/fresh.log"
    fail "install failed when the db variable was missing"
fi
grep -q "nothing to drop" "$TMP/fresh.log" || fail "missing db should report nothing to drop"
grep -q "secure boot:" "$TMP/fresh.log" || fail "install should report the secure boot state"
db=$(db_list)
printf '%s\n' "$db" | grep -q "$fp16" || fail "certificate not enrolled into the new db"

echo "sign-local selftest: ok"
