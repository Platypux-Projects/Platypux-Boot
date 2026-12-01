#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# 在宿主机上验证 der.rs / pkcs7.rs / module_sig.rs：
# 用 OpenSSL 生成的证书去签一段数据，再跑正负用例。
# 用法：tools/pkcs7-selftest.sh
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

# 签名证书（会被信任）和另一张无关证书（不该被信任）。
openssl req -x509 -newkey rsa:2048 -nodes -days 1 \
    -keyout "$TMP/db.key" -out "$TMP/db.crt" \
    -subj "/CN=platypux selftest signer" >/dev/null 2>&1
openssl req -x509 -newkey rsa:2048 -nodes -days 1 \
    -keyout "$TMP/other.key" -out "$TMP/other.crt" \
    -subj "/CN=platypux selftest stranger" >/dev/null 2>&1
openssl x509 -in "$TMP/db.crt" -outform DER -out "$TMP/db.der"
openssl x509 -in "$TMP/other.crt" -outform DER -out "$TMP/other.der"

printf 'Platypux signed payload, revision 1\n' >"$TMP/msg.bin"

# scripts/sign-file 的等价物：detached、PKCS#7 DER、不带 signedAttrs。
openssl cms -sign -binary -noattr -md sha256 -in "$TMP/msg.bin" \
    -signer "$TMP/db.crt" -inkey "$TMP/db.key" -outform DER -out "$TMP/msg.noattr.sig"
# 默认带 signedAttrs 的写法，走 CMS 的另一条验证路径。
openssl cms -sign -binary -md sha256 -in "$TMP/msg.bin" \
    -signer "$TMP/db.crt" -inkey "$TMP/db.key" -outform DER -out "$TMP/msg.attrs.sig"
# 不受信任的签名者。
openssl cms -sign -binary -noattr -md sha256 -in "$TMP/msg.bin" \
    -signer "$TMP/other.crt" -inkey "$TMP/other.key" -outform DER -out "$TMP/msg.other.sig"

# 交叉验证：这些签名本身必须能被 OpenSSL 验过，否则测的是错的东西。
openssl cms -verify -binary -noattr -inform DER -in "$TMP/msg.noattr.sig" \
    -content "$TMP/msg.bin" -certfile "$TMP/db.crt" -noverify -out /dev/null
openssl cms -verify -binary -inform DER -in "$TMP/msg.attrs.sig" \
    -content "$TMP/msg.bin" -certfile "$TMP/db.crt" -noverify -out /dev/null

# 仓库里的签名工具也得能产出同样的东西：init 生成证书，append 写尾部布局。
KEYS="$TMP/keys" "$ROOT/tools/sign.sh" init >/dev/null
cp "$TMP/msg.bin" "$TMP/msg.append.bin"
KEYS="$TMP/keys" "$ROOT/tools/sign.sh" append "$TMP/msg.append.bin" >/dev/null
openssl x509 -in "$TMP/keys/db.crt" -outform DER -out "$TMP/tool.der"

rustc --edition 2021 -O -o "$TMP/selftest" "$ROOT/tools/pkcs7-selftest.rs"
"$TMP/selftest" "$TMP/db.der" "$TMP/other.der" "$TMP/msg.bin" \
    "$TMP/msg.noattr.sig" "$TMP/msg.attrs.sig" "$TMP/msg.other.sig" \
    "$TMP/msg.append.bin" "$TMP/tool.der"
