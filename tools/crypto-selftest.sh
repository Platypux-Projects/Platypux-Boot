#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# 在宿主机上验证 src/crypto.rs：生成密钥、签一条消息、跑正负用例。
# 用法：tools/crypto-selftest.sh
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

openssl genrsa -out "$TMP/key.pem" 2048 >/dev/null 2>&1
openssl rsa -in "$TMP/key.pem" -noout -modulus >"$TMP/modulus.txt" 2>/dev/null
printf 'Platypux signed payload\n' >"$TMP/msg.bin"
openssl dgst -sha256 -sign "$TMP/key.pem" -out "$TMP/msg.sig" "$TMP/msg.bin"

rustc --edition 2021 -O -o "$TMP/selftest" "$ROOT/tools/crypto-selftest.rs"
"$TMP/selftest" "$TMP/modulus.txt" "$TMP/msg.bin" "$TMP/msg.sig"
