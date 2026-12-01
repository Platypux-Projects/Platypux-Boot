#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 PlatypuxOS contributors
#
# 签名工具链：生成密钥、签内核/模块、签 EFI 二进制、刷新信任表。
#
# 签名格式跟 Linux 一致，两条路都能走：
#   * 旁挂 <file>.sig —— PKCS#7 DER，等价于 openssl cms -sign -binary -noattr
#     -outform DER，也是 scripts/sign-file 写进模块尾部的那段字节；
#   * 追加在文件尾 —— [数据][签名][12 字节 module_signature][魔数]，
#     Linux 模块的原生布局，只有 `append` 子命令会这么做。
#
# 用法：
#   tools/sign.sh init                 # 生成 CA + 签名证书，写入 keys/，刷新 trusted.sha256
#   tools/sign.sh trust                # 只刷新 keys/trusted.sha256
#   tools/sign.sh sign <file>...       # 生成 <file>.sig
#   tools/sign.sh append <file>        # 按 Linux 模块布局把签名追加进文件
#   tools/sign.sh efi <file.efi> [out] # 用 sbsign 给 PE 签名
#   tools/sign.sh check <file>         # 用 OpenSSL 复核旁挂签名
#   tools/sign.sh install              # 装到本机：签 EFI、拷到 ESP、enroll 证书、清掉旧 PlatypuxBoot
#   tools/sign.sh remove               # 从本机撤掉：退休 ESP 目录、删启动项、删 db 证书
#   tools/sign.sh verify-env           # 检查 QEMU/OVMF 安全启动环境是否齐备#
# 环境变量：
#   KEYS       密钥目录，默认 <repo>/keys
#   DAYS       证书有效期，默认 3650
#   ESP        EFI 系统分区挂载点，默认自动找 /boot/efi、/efi、/boot
#   EFI_DIR    ESP 上的安装目录名，默认 Platypux
#   OLD_DIRS   要清掉的旧安装目录，默认 "PlatypuxBoot platypuxboot"
#   KEK_KEY    KEK 私钥，SetupMode=0 时写 db 需要
#   KEK_CERT   与 KEK_KEY 配套的证书
#
# 需要 OpenSSL 3.0 以上（`req -addext`）；签 EFI 那一步另需 sbsigntools。

set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
KEYS=${KEYS:-$ROOT/keys}
DAYS=${DAYS:-3650}
EFI_DIR=${EFI_DIR:-Platypux}
OLD_DIRS=${OLD_DIRS:-PlatypuxBoot platypuxboot}
EFIDB=$ROOT/tools/efidb.py

# SecureBoot / SetupMode / PK / KEK 这些全局变量的 GUID。
GUID_GLOBAL=8be4df61-93ca-11d2-aa0d-00e098032b8c

# Linux 模块签名尾部：魔数含结尾换行，共 28 字节；struct module_signature 12 字节。
MODULE_SIG_MAGIC='~Module signature appended~
'
PKEY_ID_PKCS7=2

die() {
    echo "sign.sh: $*" >&2
    exit 1
}

need() {
    command -v "$1" >/dev/null 2>&1 || die "missing tool: $1${2:+ ($2)}"
}

# 把 0..255 的整数写成一个大端四字节，不依赖 printf 的 \x 支持。
write_be32() {
    # POSIX printf 只认 \nnn 八进制，所以先换算再拼。
    printf "\\$(printf '%03o' $((($1 >> 24) & 255)))"
    printf "\\$(printf '%03o' $((($1 >> 16) & 255)))"
    printf "\\$(printf '%03o' $((($1 >> 8) & 255)))"
    printf "\\$(printf '%03o' $(($1 & 255)))"
}

cert_fingerprint() {
    openssl x509 -in "$1" -outform DER 2>/dev/null | sha256sum | cut -d' ' -f1
}

cmd_init() {
    need openssl
    mkdir -p "$KEYS"
    for f in "$KEYS/ca.key" "$KEYS/db.key"; do
        [ -e "$f" ] && die "$f already exists, refusing to overwrite"
    done

    # CA：只用来签发 db 证书，不进任何镜像。
    openssl req -x509 -newkey rsa:2048 -nodes -sha256 -days "$DAYS" \
        -keyout "$KEYS/ca.key" -out "$KEYS/ca.crt" \
        -subj "/CN=Platypux Secure Boot CA" \
        -addext "basicConstraints=critical,CA:TRUE" \
        -addext "keyUsage=critical,keyCertSign,cRLSign" >/dev/null 2>&1

    # 签名证书：codeSigning 用途，UEFI db 和内核签名共用这一张。
    openssl req -new -newkey rsa:2048 -nodes -sha256 \
        -keyout "$KEYS/db.key" -out "$KEYS/db.csr" \
        -subj "/CN=Platypux Image Signing Key" >/dev/null 2>&1
    cat >"$KEYS/db.ext" <<'EOF'
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature
extendedKeyUsage = codeSigning
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid
EOF
    openssl x509 -req -in "$KEYS/db.csr" -CA "$KEYS/ca.crt" -CAkey "$KEYS/ca.key" \
        -CAcreateserial -days "$DAYS" -sha256 -extfile "$KEYS/db.ext" \
        -out "$KEYS/db.crt" >/dev/null 2>&1

    chmod 600 "$KEYS/ca.key" "$KEYS/db.key"
    rm -f "$KEYS/db.csr"
    cmd_trust
}

cmd_trust() {
    [ -f "$KEYS/db.crt" ] || die "$KEYS/db.crt not found, run 'sign.sh init' first"
    tmp="$KEYS/trusted.sha256.tmp"
    {
        echo "# 由 tools/sign.sh trust 生成，请勿手改。"
        echo "# 每行：证书整段 DER 的 SHA-256，空格，证书主题。"
        # 只钉签名证书，不钉 CA：验签用的是证书自带公钥，不做链式校验。
        for crt in "$KEYS"/*.crt; do
            base=$(basename "$crt" .crt)
            [ "$base" = ca ] && continue
            printf '%s  %s\n' "$(cert_fingerprint "$crt")" \
                "$(openssl x509 -in "$crt" -noout -subject | sed 's/^subject=//')"
        done
    } >"$tmp"
    mv "$tmp" "$KEYS/trusted.sha256"
    echo "trusted keys:"
    grep -v '^#' "$KEYS/trusted.sha256" | sed 's/^/  /'
    echo "rebuild the bootloader so the new fingerprints end up in the image"
}

cmd_sign() {
    need openssl
    [ $# -gt 0 ] || die "sign needs at least one file"
    [ -f "$KEYS/db.key" ] || die "$KEYS/db.key not found, run 'sign.sh init' first"
    for f in "$@"; do
        [ -f "$f" ] || die "no such file: $f"
        # -noattr 是刻意的：与 scripts/sign-file 一致，签名直接盖在内容摘要上。
        openssl cms -sign -binary -noattr -md sha256 -in "$f" \
            -signer "$KEYS/db.crt" -inkey "$KEYS/db.key" \
            -outform DER -out "$f.sig"
        echo "signed $f -> $f.sig ($(wc -c <"$f.sig") bytes)"
    done
}

cmd_append() {
    need openssl
    [ $# -eq 1 ] || die "append needs exactly one file"
    f=$1
    [ -f "$f" ] || die "no such file: $f"
    [ -f "$KEYS/db.key" ] || die "$KEYS/db.key not found, run 'sign.sh init' first"

    sig="$f.sig"
    [ -f "$sig" ] || cmd_sign "$f" >/dev/null
    sig_len=$(wc -c <"$sig")

    # 原地追加：内核的 module_sig_check() 就是读文件尾部，不需要旁挂文件。
    cp -f "$f" "$f.orig"
    {
        cat "$sig"
        # struct module_signature：algo=0 hash=0 id_type=PKEY_ID_PKCS7
        # signer_len=0 key_id_len=0 pad[3]，最后一个大端 sig_len。
        printf "\\000\\000\\$(printf '%03o' $PKEY_ID_PKCS7)\\000\\000\\000\\000\\000"
        write_be32 "$sig_len"
        printf '%s' "$MODULE_SIG_MAGIC"
    } >>"$f"
    echo "appended $sig_len byte signature to $f (original kept as $f.orig)"
}

cmd_efi() {
    need sbsign "install sbsigntools"
    need sbverify "install sbsigntools"
    [ $# -ge 1 ] || die "efi needs an input file"
    [ -f "$KEYS/db.key" ] || die "$KEYS/db.key not found, run 'sign.sh init' first"
    in=$1
    out=${2:-"${in%.*}-signed.EFI"}

    # sbsign 打不开输出文件时只往 stderr 说一句 "open: Permission denied"，
    # 退出码照样是 0。留着上一次的旧文件不吭声，install 就会把它装上去——
    # 所以先删掉旧产物，再用 sbverify 复核一遍，别信它的返回码。
    rm -f "$out" || die "cannot replace $out (owned by another user? try sudo)"
    sbsign --key "$KEYS/db.key" --cert "$KEYS/db.crt" --output "$out" "$in"
    [ -f "$out" ] || die "sbsign produced no output for $in"
    sbverify --cert "$KEYS/db.crt" "$out" >/dev/null ||
        die "$out does not verify against $KEYS/db.crt"
    echo "signed $in -> $out"
    echo "db fingerprint: $(cert_fingerprint "$KEYS/db.crt")"
}

cmd_check() {
    need openssl
    [ $# -eq 1 ] || die "check needs one file"
    f=$1
    [ -f "$f.sig" ] || die "no such signature: $f.sig"
    openssl cms -verify -binary -inform DER -in "$f.sig" -content "$f" \
        -noverify -out /dev/null >/dev/null
    echo "$f: signature is valid"
    openssl cms -cmsout -print -inform DER -in "$f.sig" 2>/dev/null |
        grep -m1 'serialNumber' | sed 's/^/  signer /'
}


# ---------------------------------------------------------------- 本机安装

# 找到挂着 ESP 的那个目录。只要下面有 EFI/ 就当它是 ESP，不看分区类型：
# 有人把 ESP 挂在 /boot，有人挂在 /efi，还有人不挂载直接在 /boot/efi 里操作。
find_esp() {
    for d in ${ESP:-} /boot/efi /efi /boot; do
        [ -n "$d" ] || continue
        if [ -d "$d/EFI" ]; then
            echo "$d"
            return 0
        fi
        # /boot/efi 常常是 0700 root，普通用户进不去；挂载点本身还是看得见的，
        # 这样 `make sign-install-dry` 就不用 sudo 也能找到 ESP。
        if [ -d "$d" ] && mountpoint -q "$d" 2>/dev/null; then
            echo "$d"
            return 0
        fi
    done
    return 1
}

run() {
    if [ "$dry" = 1 ]; then
        echo "  would: $*"
    else
        "$@"
    fi
}

# 目录名会拼进 `$esp/EFI/` 后面，也会拼进 rm -rf 的参数里。只允许单段名字，
# 免得 `--dir ../..` 把 ESP 之外的东西带走。
check_dir_name() {
    case $1 in
        '' | . | .. | */*) die "bad directory name: $1" ;;
    esac
}

# 有签名产物且比原文件新就复用，否则用 sbsign 重签一遍。
ensure_signed() {
    found=0
    for efi in "$ROOT"/build-x86/BOOTX64.EFI "$ROOT"/build-rv/BOOTRISCV64.EFI; do
        [ -f "$efi" ] || continue
        found=1
        signed=${efi%.EFI}-signed.EFI
        if [ -f "$signed" ] && [ "$signed" -nt "$efi" ]; then
            echo "  reuse  $signed"
        else
            # sbsign 会往 stderr 打一行 "Signing Unsigned original image"，
            # 成功时不值得让这行混进安装日志；真失败就由下面的判断兜住。
            cmd_efi "$efi" "$signed" >/dev/null 2>&1 || die "sbsign failed for $efi"
            echo "  signed $signed"
        fi
    done
    [ "$found" = 1 ] || die "no EFI product found, run 'make' first"
}

# 从 ESP 的挂载点拆出 (disk, part)，efibootmgr 要这两个。
# 不用字符串截取：/dev/sda1 与 /dev/nvme0n1p1 的命名规则不一样，
# 靠 lsblk 问内核要父设备和分区号最省事。
esp_disk_part() {
    # 自测里 ESP 是临时目录，映射不到块设备，用这两个变量直接指定。
    if [ -n "${EFI_DISK:-}" ] && [ -n "${EFI_PART:-}" ]; then
        echo "$EFI_DISK $EFI_PART"
        return 0
    fi
    src=$(findmnt -no SOURCE "$1" 2>/dev/null) || return 1
    [ -b "$src" ] || return 1
    parent=$(lsblk -no PKNAME "$src" 2>/dev/null | head -1)
    part=$(lsblk -no PARTN "$src" 2>/dev/null | head -1)
    [ -n "$parent" ] && [ -n "$part" ] || return 1
    echo "/dev/$parent $part"
}

# 建/复用指向 \EFI\<dir>\ 的启动项，并把它挪到 BootOrder 最前。
#
# 复用而不是每次新建：`make sign-install` 是反复执行的东西，每次都 `-c` 一条
# 的话，BootOrder 会越滚越长，固件菜单里也会出现一堆同名项。
ensure_boot_entry() {
    esp=$1
    dir=$2
    dry=$3

    if ! command -v efibootmgr >/dev/null 2>&1; then
        echo "  skip: efibootmgr not installed (install efitools/efibootmgr)"
        return 0
    fi

    # RISC-V 机器上该指 BOOTRISCV64.EFI；两种文件都装在同一个目录里。
    loader=BOOTX64.EFI
    case $(uname -m 2>/dev/null) in
        riscv64) loader=BOOTRISCV64.EFI ;;
    esac

    if ! pair=$(esp_disk_part "$esp"); then
        echo "  skip: cannot map $esp to a block device"
        echo "        add it by hand: efibootmgr -c -d <disk> -p <part> -L Platypux -l \\EFI\\$dir\\$loader"
        return 0
    fi
    disk=${pair% *}
    part=${pair#* }

    if [ "$dry" = 1 ]; then
        echo "  would: efibootmgr -c -d $disk -p $part -L Platypux -l \\EFI\\$dir\\$loader"
        echo "  would: efibootmgr -o <new>,<rest of BootOrder>"
        return 0
    fi

    ids=$(boot_entry_ids "$dir") || ids=
    if [ -n "$ids" ]; then
        id=$(printf '%s\n' "$ids" | head -n 1)
        echo "  reuse  Boot$id (\\EFI\\$dir\\)"
        efibootmgr -b "$id" -a >/dev/null 2>&1 ||
            echo "  warning: cannot re-activate Boot$id"
    else
        out=$(efibootmgr -c -d "$disk" -p "$part" -L Platypux \
            -l "\\EFI\\$dir\\$loader" 2>&1) || {
            echo "  failed: efibootmgr could not create a boot entry" >&2
            printf '%s\n' "$out" | sed 's/^/  /' >&2
            return 1
        }
        printf '%s\n' "$out" | sed 's/^/  /'
        # efibootmgr 会回打一遍完整列表，新建的那条带 "*" 标记。
        id=$(printf '%s\n' "$out" |
            sed -n 's/^Boot\([0-9A-Fa-f]\{4\}\)\*.*/\1/p' | head -n 1)
        if [ -z "$id" ]; then
            echo "  warning: entry created but its number cannot be parsed"
            return 0
        fi
    fi

    # `-o` 是整份重写 BootOrder，所以必须把现有的顺序原样带上，
    # 只把本项换到最前面。
    order=$(efibootmgr 2>/dev/null |
        sed -n 's/^BootOrder:[[:space:]]*//p' |
        tr ',' '\n' | grep -v "^$id$" | tr '\n' ',' | sed 's/,$//')
    if [ -n "$order" ]; then
        order="$id,$order"
    else
        order=$id
    fi
    efibootmgr -o "$order" >/dev/null 2>&1 ||
        echo "  warning: cannot put Boot$id at the front of BootOrder"
    echo "  BootOrder: $order"
}

cmd_install() {
    esp=
    dir=$EFI_DIR
    olds=$OLD_DIRS
    do_enroll=1
    do_drop=1
    boot_entry=0
    dry=0
    kek_key=${KEK_KEY:-}
    kek_cert=${KEK_CERT:-}

    while [ $# -gt 0 ]; do
        case $1 in
            --esp) esp=$2; shift 2 ;;
            --dir) dir=$2; shift 2 ;;
            --old) olds=$2; shift 2 ;;
            --no-enroll) do_enroll=0; shift ;;
            --no-drop) do_drop=0; shift ;;
            --boot-entry) boot_entry=1; shift ;;
            --kek-key) kek_key=$2; shift 2 ;;
            --kek-cert) kek_cert=$2; shift 2 ;;
            -n | --dry-run) dry=1; shift ;;
            *) die "install: unknown option $1" ;;
        esac
    done

    [ -f "$KEYS/db.crt" ] || die "$KEYS/db.crt not found, run 'sign.sh init' first"
    check_dir_name "$dir"

    if [ -z "$esp" ]; then
        esp=$(find_esp) ||
            die "no ESP found (looked for EFI/ under /boot/efi, /efi, /boot); pass --esp, or use sudo"
    fi
    [ -d "$esp" ] || die "no such directory: $esp"

    if [ "$dry" = 0 ] && [ "$(id -u)" != 0 ]; then
        [ -w "$esp/EFI" ] || die "need root to write $esp and the firmware variables: sudo make sign-install"
    fi

    echo "esp:   $esp"
    echo "dir:   EFI/$dir"
    echo "keys:  $KEYS"

    echo "== sign EFI products"
    ensure_signed

    echo "== install to ESP"
    target=$esp/EFI/$dir
    run mkdir -p "$target"
    for efi in "$ROOT"/build-x86/BOOTX64-signed.EFI "$ROOT"/build-rv/BOOTRISCV64-signed.EFI; do
        [ -f "$efi" ] || continue
        name=$(basename "$efi" -signed.EFI).EFI
        if [ -f "$target/$name" ] && ! cmp -s "$efi" "$target/$name"; then
            backup=$target/$name.bak-$(date +%Y%m%d-%H%M%S)
            # dry run 时 run 已经把 "would: cp ..." 打出来了，不要再补一行。
            [ "$dry" = 1 ] || echo "  backup $backup"
            run cp "$target/$name" "$backup"
        fi
        # 先写 .new 再改名：中途断电不会留下半截的引导文件。
        run cp "$efi" "$target/$name.new"
        run mv -f "$target/$name.new" "$target/$name"
        [ "$dry" = 1 ] || echo "  install $target/$name"
    done

    echo "== drop old PlatypuxBoot"
    stamp=$(date +%Y%m%d-%H%M%S)
    removed_any=0
    for old in $olds; do
        if [ "$old" = "$dir" ]; then
            continue
        fi
        if [ -d "$esp/EFI/$old" ]; then
            removed_any=1
            [ "$dry" = 1 ] || echo "  retire EFI/$old -> EFI/.platypux-backup-$stamp/$old"
            run mkdir -p "$esp/EFI/.platypux-backup-$stamp"
            run mv "$esp/EFI/$old" "$esp/EFI/.platypux-backup-$stamp/$old"
        fi
        # 有些安装只留了单个文件，没有自己的目录。
        for stray in "$esp/EFI/$old.efi" "$esp/EFI/$old.EFI"; do
            [ -f "$stray" ] || continue
            removed_any=1
            [ "$dry" = 1 ] || echo "  retire ${stray#"$esp"/} -> EFI/.platypux-backup-$stamp/"
            run mkdir -p "$esp/EFI/.platypux-backup-$stamp"
            run mv "$stray" "$esp/EFI/.platypux-backup-$stamp/"
        done
    done
    [ "$removed_any" = 1 ] || echo "  nothing to remove"

    if [ "$boot_entry" = 1 ]; then
        echo "== boot entry"
        ensure_boot_entry "$esp" "$dir" "$dry"
    fi

    if [ -d "${EFIDB_EFIVARS:-/sys/firmware/efi/efivars}" ]; then
        args=
        [ -n "$kek_key" ] && args="$args --kek-key $kek_key"
        [ -n "$kek_cert" ] && args="$args --kek-cert $kek_cert"
        [ "$dry" = 1 ] && args="$args --dry-run"

        if [ "$do_drop" = 1 ]; then
            echo "== remove old certificates from db"
            # shellcheck disable=SC2086
            out=$("$EFIDB" $args drop --subject PlatypuxBoot) ||
                die "could not remove old certificates; the EFI files are already installed"
            printf '%s\n' "$out" | sed 's/^/  /'
        fi
        if [ "$do_enroll" = 1 ]; then
            echo "== enroll signing certificate"
            # shellcheck disable=SC2086
            out=$("$EFIDB" $args enroll "$KEYS/db.crt") ||
                die "could not enroll $KEYS/db.crt; the EFI files are already installed"
            printf '%s\n' "$out" | sed 's/^/  /'
        fi
    else
        echo "== firmware variables"
        echo "  skip: ${EFIDB_EFIVARS:-/sys/firmware/efi/efivars} not present (legacy boot?)"
    fi

    echo
    echo "done. db fingerprint: $(cert_fingerprint "$KEYS/db.crt")"
    if [ "$dry" = 1 ]; then
        echo "(dry run: nothing was written)"
    else
        echo "old files are under $esp/EFI/.platypux-backup-*; remove them once you are happy"
        report_secure_boot
    fi
}

# ---------------------------------------------------------------- 本机卸载

# 列出指向 \EFI\<dir>\ 的启动项编号（4 位十六进制，不含 Boot 前缀）。
# 只比对设备路径里的那一段，不看描述文字——描述是给人看的，改一次就没了。
boot_entry_ids() {
    command -v efibootmgr >/dev/null 2>&1 || return 1
    # 读不到（没有 efivars、不是 EFI 启动）就当没有启动项，不要冒充“工具没装”。
    out=$(efibootmgr -v 2>/dev/null) || return 0
    printf '%s\n' "$out" |
        awk -v d="$1" '
            BEGIN { want = "\\EFI\\" d "\\" }
            /^Boot[0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]/ && index($0, want) {
                print substr($0, 5, 4)
            }'
}

# 变量文件前 4 字节是属性，第 5 字节才是值。
var_byte() {
    f=${EFIDB_EFIVARS:-/sys/firmware/efi/efivars}/$1
    [ -f "$f" ] || return 1
    od -An -tu1 -j4 -N1 "$f" 2>/dev/null | tr -d ' '
}

secure_boot_state() {
    var_byte "SecureBoot-$GUID_GLOBAL"
}

# 装完把固件到底查不查签名说清楚。SetupMode=1 时 Secure Boot 一定没生效，
# 这时候"证书已 enroll"很容易被读成"已经受保护了"。
report_secure_boot() {
    if [ ! -d "${EFIDB_EFIVARS:-/sys/firmware/efi/efivars}" ]; then
        echo "secure boot: not applicable (no efivars here, legacy boot)"
        return 0
    fi
    if sb=$(secure_boot_state); then :; else sb=?; fi
    if sm=$(var_byte "SetupMode-$GUID_GLOBAL"); then :; else sm=?; fi
    case $sb:$sm in
        1:0) echo "secure boot: on (SecureBoot=1, SetupMode=0); signatures are enforced" ;;
        1:1) echo "secure boot: reports on but has no PK (SetupMode=1); nothing is enforced yet" ;;
        0:1) echo "secure boot: off (SecureBoot=0, SetupMode=1); nothing is enforced until a PK is enrolled" ;;
        0:0) echo "secure boot: off (SecureBoot=0, SetupMode=0); keys are in place, switch it on in firmware setup" ;;
        *) echo "secure boot: state unreadable (SecureBoot=$sb, SetupMode=$sm)" ;;
    esac
    if [ "$sm" = 1 ]; then
        echo "  'sudo make sign-factory-keys' installs the firmware's own PK/KEK/dbx;"
        echo "  do that before switching Secure Boot on, or the firmware will not boot anything"
    fi
}

cmd_remove() {
    esp=
    dir=$EFI_DIR
    keep_files=0
    keep_cert=0
    keep_entry=0
    keep_entry_set=0
    purge=0
    dry=0
    kek_key=${KEK_KEY:-}
    kek_cert=${KEK_CERT:-}

    while [ $# -gt 0 ]; do
        case $1 in
            --esp) esp=$2; shift 2 ;;
            --dir) dir=$2; shift 2 ;;
            --keep-files) keep_files=1; shift ;;
            --keep-cert) keep_cert=1; shift ;;
            --keep-boot-entry) keep_entry=1; keep_entry_set=1; shift ;;
            --purge) purge=1; shift ;;
            --kek-key) kek_key=$2; shift 2 ;;
            --kek-cert) kek_cert=$2; shift 2 ;;
            -n | --dry-run) dry=1; shift ;;
            *) die "remove: unknown option $1" ;;
        esac
    done

    # 这里刻意不要求 keys/db.crt 存在：密钥丢了也得能把机器上的东西撤掉。
    check_dir_name "$dir"

    if [ -z "$esp" ]; then
        esp=$(find_esp) ||
            die "no ESP found (looked for EFI/ under /boot/efi, /efi, /boot); pass --esp, or use sudo"
    fi
    [ -d "$esp" ] || die "no such directory: $esp"

    if [ "$dry" = 0 ] && [ "$(id -u)" != 0 ]; then
        [ -w "$esp/EFI" ] || die "need root to write $esp and the firmware variables: sudo make sign-remove"
    fi

    echo "esp:   $esp"
    echo "dir:   EFI/$dir"

    stamp=$(date +%Y%m%d-%H%M%S)

    # --keep-files 的意思是“这套安装还留着”，那删掉它的启动项就只剩一堆
    # 进不去的文件。除非明确要求，否则跟着保留。
    if [ "$keep_files" = 1 ] && [ "$keep_entry_set" = 0 ]; then
        keep_entry=1
    fi

    # 顺序是文件、启动项、证书。中途失败时希望留下的是“没有引导器”，
    # 而不是“引导器还在、签它的证书没了”——后者在 Secure Boot 开着时
    # 既起不来也看不出原因。
    if [ "$keep_files" = 1 ]; then
        echo "== ESP files"
        echo "  kept (--keep-files)"
    else
        echo "== remove files from ESP"
        target=$esp/EFI/$dir
        if [ -d "$target" ]; then
            if [ "$purge" = 1 ]; then
                [ "$dry" = 1 ] || echo "  purge EFI/$dir"
                run rm -rf "$target"
            else
                [ "$dry" = 1 ] ||
                    echo "  retire EFI/$dir -> EFI/.platypux-removed-$stamp/$dir"
                run mkdir -p "$esp/EFI/.platypux-removed-$stamp"
                run mv "$target" "$esp/EFI/.platypux-removed-$stamp/$dir"
            fi
        else
            echo "  nothing to remove"
        fi
    fi

    if [ "$keep_entry" = 1 ]; then
        echo "== boot entries"
        echo "  kept (--keep-boot-entry)"
    elif ids=$(boot_entry_ids "$dir"); then
        echo "== boot entries"
        if [ -z "$ids" ]; then
            echo "  none point at \\EFI\\$dir\\"
        else
            for id in $ids; do
                [ "$dry" = 1 ] || echo "  delete Boot$id"
                run efibootmgr -b "$id" -B
            done
        fi
    else
        echo "== boot entries"
        echo "  skip: efibootmgr not installed"
    fi

    vars_dir=${EFIDB_EFIVARS:-/sys/firmware/efi/efivars}
    if [ "$keep_cert" = 1 ]; then
        echo "== firmware db"
        echo "  kept (--keep-cert)"
    elif [ -d "$vars_dir" ]; then
        args=
        [ -n "$kek_key" ] && args="$args --kek-key $kek_key"
        [ -n "$kek_cert" ] && args="$args --kek-cert $kek_cert"
        [ "$dry" = 1 ] && args="$args --dry-run"

        # 指纹优先，只删这一张。keys/ 丢了才退回按主题匹配：卸不掉比
        # 多删一张自己签的证书难受得多。
        drop_args="--subject Platypux"
        if [ -f "$KEYS/db.crt" ]; then
            drop_args="$drop_args --fingerprint $(cert_fingerprint "$KEYS/db.crt")"
        fi

        echo "== remove signing certificate from db"
        # shellcheck disable=SC2086
        out=$("$EFIDB" $args drop $drop_args) ||
            die "could not remove the certificate; the EFI files are already gone"
        printf '%s\n' "$out" | sed 's/^/  /'
    else
        echo "== firmware db"
        echo "  skip: $vars_dir not present (legacy boot?)"
    fi

    if [ "$keep_cert" = 0 ] && [ "$(secure_boot_state || echo 0)" = 1 ]; then
        echo
        echo "note: Secure Boot is on and the signing certificate is gone."
        if [ "$keep_files" = 1 ]; then
            echo "      EFI/$dir still holds signed binaries; the firmware will refuse them now."
        elif [ "$purge" = 0 ]; then
            echo "      EFI/.platypux-removed-$stamp can only be booted again after re-enrolling."
        fi
    fi

    echo
    if [ "$dry" = 1 ]; then
        echo "(dry run: nothing was written)"
    else
        echo "done. signing keys are still in $KEYS (delete that directory to forget them)"
    fi
}

cmd_verify_env() {
    ok=1
    for t in qemu-system-x86_64 openssl; do
        if command -v "$t" >/dev/null 2>&1; then
            echo "  ok   $t"
        else
            echo "  MISS $t"
            ok=0
        fi
    done
    for t in sbsign sbverify virt-fw-vars; do
        if command -v "$t" >/dev/null 2>&1; then
            echo "  ok   $t"
        else
            echo "  warn $t  (sbsigntools / python3-virt-firmware)"
        fi
    done
    for f in /usr/share/OVMF/OVMF_CODE.secboot.fd /usr/share/OVMF/OVMF_VARS.fd; do
        if [ -f "$f" ]; then
            echo "  ok   $f"
        else
            echo "  warn $f"
            ok=0
        fi
    done
    [ "$ok" = 1 ] || die "minimum set for a secure boot test is missing"
}

case ${1:-} in
init) shift && cmd_init "$@" ;;
trust) shift && cmd_trust "$@" ;;
sign) shift && cmd_sign "$@" ;;
append) shift && cmd_append "$@" ;;
efi) shift && cmd_efi "$@" ;;
check) shift && cmd_check "$@" ;;
install) shift && cmd_install "$@" ;;
remove) shift && cmd_remove "$@" ;;
verify-env) shift && cmd_verify_env "$@" ;;
*)
    sed -n '2,/^$/p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac
