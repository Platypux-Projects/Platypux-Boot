# 安全启动与镜像签名

这部分管两道门，各自独立：

1. **固件层的门**：UEFI 用 `db` 里的证书校验 `BOOTX64.EFI` 的 PE 签名。引导器自己对此无能为力，只能读 `SecureBoot` 变量知道门是开还是关，然后决定第二道门要不要锁死。
2. **引导器层的门**：加载内核、initrd、device tree、模块之前，按 Linux 的格式验一遍签名。固件根本不知道这些文件长什么样，`boot.cfg` 指向哪儿它就执行哪儿，所以这道门必须由引导器自己关。

签名格式刻意跟 Linux 对齐（`scripts/sign-file` / `PKCS#7 SignedData`），不用自定义 blob：签出来的东西换个内核、换个引导器也能互认，工具链是现成的 OpenSSL。引导器这边除了 UEFI 本身没有任何外部依赖，也没有绑定 Platypux 内核的私有格式——把它单独拎出来当独立项目用，`crypto.rs` 到 `verify.rs` 这几个文件可以整体搬走。实现分布在 `src/crypto.rs`（SHA-256 + RSA）、`src/der.rs`（DER 读取）、`src/pkcs7.rs`（SignedData 验签）、`src/module_sig.rs`（尾部布局）、`src/keys.rs`（信任表）、`src/secureboot.rs`（固件状态与策略）、`src/verify.rs`（按文件校验）。

## 签名长什么样

两种放法，都源自 Linux 模块签名：

```
旁挂：  kernel.elf  +  kernel.elf.sig        # .sig 就是 PKCS#7 DER
追加：  [数据][签名][12 字节 struct][魔数]     # sign-file 的原始布局
```

`.sig` 的内容和 `openssl cms -sign -binary -noattr -md sha256 -outform DER` 的输出逐字节相同，也就是 `sign-file` 写进模块尾部的那个 blob。追加布局里，12 字节结构体是 `struct module_signature`：

| 偏移 | 字段 | 本实现写入 |
| --- | --- | --- |
| 0 | `algo` | 0（PKCS#7 内部自带算法） |
| 1 | `hash` | 0（同上） |
| 2 | `id_type` | 2 = `PKEY_ID_PKCS7` |
| 3 | `signer_len` | 0 |
| 4 | `key_id_len` | 0 |
| 5..8 | `__pad[3]` | 0 |
| 8..12 | `sig_len` | 大端，签名字节数 |

魔数是 `~Module signature appended~\n`，**结尾那个换行也算在内**，共 28 字节；结构体 12 字节，所以尾部固定占 40 字节。切分只信任 `sig_len` 字段本身：`sig_len == 0` 或超过结构体之前的数据长度，一律当作"尾部不自洽"而拒绝，不做任何猜测。

内核镜像只接受旁挂签名。原因很实际：bzImage 的 `init_size`、我们的 native ELF 加载路径、RISC-V Image 的 `image_size` 都是按整个文件算的，尾巴上多出 1 KB 会让尺寸字段对不上；而模块是不透明 blob，追加多少字节都不影响谁。

## 只认什么

`pkcs7::verify` 的接受面是故意窄的：

| 维度 | 接受 | 拒绝 |
| --- | --- | --- |
| 外层结构 | `ContentInfo` → `SignedData` | 裸 RSA 签名、PEM、其它 CMS 类型 |
| 摘要 | SHA-256 | SHA-1 / SHA-384 / SHA-512 |
| 公钥 | RSA-2048，PKCS#1 v1.5（`rsaEncryption` 或 `sha256WithRSAEncryption`） | RSA-PSS、ECDSA、其它位宽 |
| 证书 | 签名里自带的一张或多张 X.509，公钥直接从 `SubjectPublicKeyInfo` 取 | 需要链式推导的证书 |
| 信任 | 证书整段 DER 的 SHA-256 命中内置表 | 表里没有的一律不认，哪怕链能走到受信任的 CA |

不做的检查也列清楚，免得误以为有：证书有效期、KeyUsage、CRL/OCSP 吊销、证书链到 CA 的路径长度。这是"钉死指纹"的模型——和 Linux 把公钥编进内核一样，撤销只能靠重编镜像。想换钥，就换 `keys/trusted.sha256` 再构建。

`SignedData` 里 `certificates [0]` 的每个 `Certificate` 都会算指纹，只有命中信任表的才继续解析公钥；验签成功返回的也是这张证书的指纹，日志里打前 8 字节，方便对照 `sign.sh trust` 的输出。

## signedAttrs 的两条路径

`openssl cms -sign` 默认会带 signedAttrs（contentType、signingTime、messageDigest、SMIME Capabilities），`sign-file` 和我们的 `sign.sh` 则显式加 `-noattr`。两种都得能验，两者的摘要对象不一样：

- **不带 signedAttrs**：签名直接盖在内容摘要上，`rsa_verify(cert_key, sig, sha256(file))` 就完了。
- **带 signedAttrs**：签名盖在 **signedAttrs 的 DER** 上。而 signedAttrs 在 SignerInfo 里是按 `[0] IMPLICIT` 编码的，签名算的却是把它当成 `SET OF Attribute` 重新编码的字节。所以这里必须把标签换回 `0x31`、长度重新编码后再哈希（`der::hash_wrapped`），然后额外比对属性里的 `messageDigest` 是否等于文件哈希——前者证明"属性是签名者说的"，后者把属性绑回文件内容，两条都过才算数。

`hash_wrapped` 只处理到 3 字节长度。signedAttrs 撑到 16 MB 才会溢出这个范围，出现在这里的可能性为零。

## 校验发生在哪一步

`proto::require_signature(path, kind)` 是所有协议共用的闸门，位置都在"把文件读进内存之后、解析之前"：

| 协议 | 被校验的对象 |
| --- | --- |
| native | 内核 ELF（`Kind::Image`）、initrd、DTB、每个 module（`Kind::Module`） |
| multiboot2 | 内核、每个 module、initrd |
| linux | bzImage / RISC-V Image、initrd、FDT |

顺序是先读文件算哈希、再决定是否继续，所以被篡改的镜像连 ELF 头都不会被解析。代价是同一个文件读两遍（一遍校验、一遍加载），换来的好处是加载路径完全不用改，也不用为"验过的字节"额外留一份内存。纯 Rust 的 SHA-256 没有 SHA-NI 加速，速度大概和固件从 FAT 读文件同一量级。

不校验的东西：`boot.cfg` 自己（菜单要读它，验签策略也从它里面来，这是个先有鸡还是先有蛋的位置），以及引导器自身（那是固件层的事）。也**没有**做 TPM 度量/扩展 PCR。

## 策略：verify 与 Secure Boot 的组合

`boot.cfg` 里的全局键 `verify` 决定策略，`secureboot::init` 在菜单显示前把固件变量读进来，一起算出模式：

| `verify` | `SecureBoot` | 模式 | 没有签名 | 签名无效 |
| --- | --- | --- | --- | --- |
| `auto`（默认） | 1 | `enforce` | 拒绝 | 拒绝 |
| `auto` | 0 | `lenient` | 放行，打一行日志 | 拒绝 |
| `on` | 任意 | `enforce` | 拒绝 | 拒绝 |
| `off` | 任意 | `off` | 不读文件、不算哈希 | 不验 |

`lenient` 的取舍是：没有签名可能只是还没铺开签名流程，放行；但**有签名却验不过**一定意味着文件被动过或签名被换过，没有理由放行。`enforce` 下没有内置任何信任证书时同样是拒绝——拿不到信任锚就不能声称验过，此时日志会明说 `no trusted key compiled in`。

`SecureBoot` 和 `SetupMode` 都是 `EFI_GLOBAL_VARIABLE`（`8BE4DF61-93CA-11D2-AA0D-00E098032B8C`）下的单字节变量，经 `runtime_services->GetVariable` 读取。老固件上 `SecureBoot` 可能不存在，缺席按 0 处理（规范允许）；读失败不会 panic，只当没开。

启动时固定打一行：

```
Secure Boot: off, setup mode: on, verify: lenient (1 trusted key)
```

`setup mode: on` 意味着固件还没有 `PK`，此时它自己不做校验，`SecureBoot` 也必然是 0；看到这一行说明平台密钥没铺。

## 工具链

`tools/sign.sh` 一条脚本管完，只依赖 `openssl`（3.0 以上，`req -addext`），签 EFI 那一步额外要 `sbsigntools`，动固件 `db` 那一步要 `python3`：

```sh
tools/sign.sh init                 # 建 CA + 签名证书（RSA-2048/SHA-256），刷新 keys/trusted.sha256
tools/sign.sh trust                # 只按 keys/*.crt 重刷信任表
tools/sign.sh sign  <file>...      # 生成 <file>.sig（旁挂，PKCS#7 DER）
tools/sign.sh append <file>        # Linux 模块布局，签名追加进文件，原件留 <file>.orig
tools/sign.sh efi   <in> [out]     # sbsign 签 PE，默认输出 <in>-signed.EFI
tools/sign.sh check <file>         # 用 OpenSSL 复核旁挂签名
tools/sign.sh install              # 装到本机，见下一节
tools/sign.sh remove               # 从本机撤掉，见"从本机卸掉"
tools/sign.sh verify-env           # 检查 qemu/OVMF/sbsigntools 是否齐备
```

典型流程：

```sh
make keys                          # 等价于 tools/sign.sh init
make                               # 重编，新指纹进镜像
tools/sign.sh sign out/kernel.elf out/initrd.cpio
tools/sign.sh append out/driver.mod
make sign                          # 给 BOOTX64.EFI / BOOTRISCV64.EFI 打 PE 签名

sudo make sign-install             # 装到本机，见下一节
sudo make sign-factory-keys        # 机器上没有 PK 时才需要，见"机器上一个密钥都没有"
make db-esl                        # 固件设置页只认文件时用，见"固件设置页只认 EFI Signature List"
```

`keys/` 下只有 `trusted.sha256` 进仓库，私钥、证书、CSR、`.orig` 都被 `.gitignore` 挡住。信任表是编译期 `include_str!` 进去的，改完必须重编才生效；`Makefile` 把 `keys/trusted.sha256` 列进了依赖，`make` 会自动感知。

信任表最多 8 条（`keys::MAX_TRUSTED`），够放"旧钥 + 新钥"做轮换。解析时遇 `#` 截断，只认每行前 64 个十六进制字符，格式不对的行静默跳过——空表和写错表在行为上没有区别，都是"谁都不信"，`enforce` 下等于谁都起不来，这一点要清楚。

## 装到本机

`make sign-install` 把上面这套东西真正落到这台机器上：

1. 用 `sbsign` 给 `build-x86/BOOTX64.EFI`、`build-rv/BOOTRISCV64.EFI` 打 PE 签名；
2. 拷到 `$ESP/EFI/Platypux/`，同名旧文件先备份成 `.bak-<时间>`；
3. 把旧的 `EFI/PlatypuxBoot/`（或单个 `PlatypuxBoot.efi`）挪进 `EFI/.platypux-backup-<时间>/`；
4. 用 `efibootmgr` 建一条指向 `\EFI\Platypux\BOOTX64.EFI` 的启动项，并把它挪到 `BootOrder` 最前；
5. 从固件 `db` 里删掉 subject 含 `PlatypuxBoot` 的证书，再把 `keys/db.crt` enroll 进去。

要写 ESP 和固件变量，必须 root：

```sh
make sign-install-dry          # 先看会做什么，不写任何东西
sudo make sign-install
```

以 `sudo` 跑完之后，`Makefile` 会把 `build-x86`、`build-rv`、`build/cargo` 的属主改回 `$SUDO_UID`，否则下一次普通用户编译会撞上 root 属主的中间文件。

不碰 `EFI/BOOT/BOOTX64.EFI`。那个路径是固件的 fallback，Fedora、Windows 都可能指着它，改它等于把别人的启动项一起换掉。

启动项是**复用**而不是每次新建的：先按设备路径 `\EFI\Platypux\` 找现成的 `Boot####`，有就 `-b <id> -a` 重新激活，没有才 `-c` 建一条；然后 `efibootmgr -o` 把这一条换到 `BootOrder` 最前，其余顺序原样保留。每次 `-c` 一条的话，反复安装会让固件菜单里堆满同名项。RISC-V 机器上自动指 `BOOTRISCV64.EFI`。`efibootmgr` 没装、或者 ESP 映射不到块设备时只打一行 `skip:`，不中断安装。

### 写 db 的前提

固件只在两种情况下接受写 `db`：

- `SetupMode=1`：固件里还没有 `PK`，直接写就行，`efidb.py` 会自动去掉 `TIME_BASED_AUTHENTICATED_WRITE_ACCESS` 位；
- 手上有 `KEK` 私钥：用 `--kek-key`/`--kek-cert` 签一个 `EFI_VARIABLE_AUTHENTICATION_2` 再写。

两条都不满足时脚本会停下，报错里写清楚缺什么。进 setup mode 只能去固件设置里清 `PK`（不同主板叫 `Clear Secure Boot Keys`、`Reset to Setup Mode` 之类），没有命令行工具能替这一步。

还有一层拦路的：不少主板把 `PK`/`KEK`/`db`/`dbx` 这几个变量标成 `immutable`，内核在 inode 层就直接回 `EPERM`，root 也一样。`lsattr` 能看见那个 `i`：

```sh
$ lsattr /sys/firmware/efi/efivars/db-d719b2cb-3d3a-4596-a3bc-dad00e67656f
----i----------------- /sys/firmware/efi/efivars/db-...
```

`efidb.py` 写之前会把它清掉、写完再挂回去，日志里会多一行 `unset immutable flag on db-…`。手工用 `efi-updatevar`/`sbctl` 的人得自己 `chattr -i`，否则拿到的是同一个 `Operation not permitted`。

enroll 完、`SecureBoot` 打开之后，`verify=auto` 会自动切到 `enforce`。开之前先确认内核、initrd、模块都签过，否则机器会停在引导器的拒绝信息上。

### 机器上一个密钥都没有

清过密钥的主板是另一个样子：`SetupMode=1`，`PK`、`KEK`、`db`、`dbx` 四个变量**都不存在**，只剩固件只读的 `PKDefault`、`KEKDefault`、`dbDefault`、`dbxDefault`（都挂在全局 GUID `8be4df61-…` 下）。这种机器上 `db` 不存在不是故障：

- `drop` 当作无事可做，于是"文件装好了、删旧证书那步失败"这种半途停下的情况不会出现；
- `enroll` 现场建一个 `db`，并且以固件的 `dbDefault` 为底。

空 `db` 才是危险的选择：它把厂商证书全丢了，之后只要有人 enroll `PK`，`shim`/`grub` 立刻起不来。以 `dbDefault` 起步之后，`db` 里是"出厂证书 + Platypux 的证书"，`Secure Boot` 一开两边都能起。

但光有 `db` 不会让固件开始校验：没有 `PK`，固件永远停在 setup mode，`SecureBoot` 恒为 0。`make sign-factory-keys` 把固件自己的 `PKDefault`/`KEKDefault`/`dbxDefault` 装成 `PK`/`KEK`/`dbx`，效果接近 BIOS 里的"恢复出厂密钥"，区别是它不动 `db`，我们的证书还在：

```sh
sudo make sign-factory-keys-dry     # 只打印会写哪几个变量
sudo make sign-factory-keys
# 重启，进固件设置把 Secure Boot 打开
```

它只在 `SetupMode=1` 时干活，按 `dbx → KEK → PK` 的顺序写：写 `PK` 就是离开 setup mode 的那一刻，之后任何 `db`/`KEK` 写入都要签名，所以 `PK` 排在最后，前面每一步失败都还来得及停手。`dbx` 是吊销名单，写不进去时只警告不中断——为它把"离开 setup mode"这条路堵死不划算。已经存在的变量一律跳过，重复执行是空操作。

反过来，`db` 不存在而 `SetupMode=0` 是真正的坏状态（密钥被清了一半、固件却在用户模式），`efidb.py` 会直接报错，让人回固件里恢复，而不是硬写一个进去。

还有些 AMI 主板更别扭：明明 `SetupMode=1`，裸写 `db`/`dbx`/`KEK` 却一律回 `EFI_INVALID_PARAMETER`（`efidb` 看到的是 `Invalid argument`）。它不认的是"没有认证信封的写"，跟签名者是谁无关——setup mode 下它本来也不验证签名。遇到这种固件，`efidb` 会自动补一个 `EFI_VARIABLE_AUTHENTICATION_2`（用 `keys/db.key` 签）再写一次，日志里多一行 `plain write refused, retrying with an authentication header`。

连信封也被拒的话，先用探测把责任分清楚：

```sh
sudo tools/efidb.py probe
```

它写几个不同大小的一次性 NV 变量、读回来、再删掉，结论只有三种：全部成功（固件能写 NVRAM，挡的是 Secure Boot 那四个变量本身，去固件设置里解锁——AMI 通常在 `Key Management`，或把 Secure Boot 模式切到 `Custom`）、小能写大不能（单变量上限装不下 `db`，只能用它自己的密钥菜单）、一个都写不进（NVRAM 写被整体锁死，先解决这个再谈签名）。

装完 `install` 会打一行 `secure boot:` 说明固件到底查不查签名——`SecureBoot=0, SetupMode=1` 就是"证书在，但还没人执行它"，别把"已 enroll"读成"已受保护"。

### 固件设置页只认 EFI Signature List

有些 AMI 主板的 `Key Management` 根本不给系统写 `db` 的机会：裸写回 `EFI_INVALID_PARAMETER`，连补认证信封也一样，界面里只剩下"从文件载入"。它要的不是 PEM 证书，而是一份 `EFI_SIGNATURE_LIST` 二进制——`GUID + <list_size, header_size, signature_size>`，后面跟若干"owner GUID + 内容"的条目。`efidb.py esl` 负责拼这个：

```sh
make db-esl        # 等价于
                   # tools/efidb.py esl --base dbDefault --x509 keys/db.crt \
                   #   --sha256 build-x86/BOOTX64-signed.EFI \
                   #             build-rv/BOOTRISCV64-signed.EFI \
                   #   -o keys/db.dbx
```

`keys/db.dbx` 是三层叠起来的：

- **厂商证书**（固件 `dbDefault` 里那 12 条：ASUS ×2、Microsoft 三个 CA、Canonical）：`Replace` 方式载入时 Fedora 的 `shim`/`grub` 仍能起；
- **我们的证书**（`EFI_CERT_X509`，`CN=Platypux Image Signing Key`）：之后重签的镜像照样能过；
- **当前两个镜像的 SHA-256**（`EFI_CERT_SHA256`）：给只按哈希比对的固件兜底。

**别只放哈希。** `sbsign` 会往 PKCS#7 里写 `signingTime`，同样的输入今天和明天签出来是两份不同的字节，纯哈希的 `db` 在下次 `make sign` 之后就全废了。证书条目不受影响，所以两个都放。

载入的顺序：

```sh
make db-esl                    # 先签、再算哈希，文件里记的是这一批字节
sudo make sign-install-files   # 只拷文件进 ESP，故意不重签
# 重启进固件设置 → Key Management → db → Append/Replace from file
#   Replace 也行：文件里带着厂商证书，Fedora 照旧能起
# 最后把 Secure Boot 打开
```

`make sign-install-files` 不重新签名是有意的：`db` 里的哈希对应 `db-esl` 那一刻签出来的字节，再签一次就对不上（好在证书条目还兜得住）。

条目里的 owner GUID 默认全零，跟固件自带的那份一样；想标成自己的可以用 `--owner <guid>`：

```sh
tools/efidb.py esl --base dbDefault --x509 keys/db.crt --owner 4f1c3f2e-1111-2222-3333-444455556666 \
    -o keys/db.dbx
```

固件不拿 owner 做任何判断（它只是"谁放进去的"标记），所以自己进 UEFI 菜单载入的文件，GUID 跟 `dbDefault` 不同完全没问题。

反过来，`tools/efidb.py dump --var dbx -o keys/dbx.bin` 把固件里任何一个变量原样导出成同一格式的文件，备份或者拿到另一台机器上载入都行。`db` 现在是空的，`dump --var dbDefault` 也能看看出厂清单长什么样。

### 旧证书怎么删

`efidb.py drop` 按 subject 子串匹配，默认是 `PlatypuxBoot`；也可以 `--fingerprint` 直接给 DER 的 SHA-256。它只删命中的条目，同一张 `EFI_SIGNATURE_LIST` 里的其它证书原样保留，删空的表整张丢掉。没命中就打印 `nothing to drop` 返回，不会为了"刷新一下"把整个变量重写一遍。

文件与变量是两件事，脚本都做，顺序是先文件后变量。变量写失败时机器上至少已经是新的引导器，报错会说明"文件已装好、证书没进去"。

### 回滚

- ESP：旧文件在 `EFI/.platypux-backup-<时间>/`，挪回去即可。
- 固件 `db`：每次写入前把变量的**旧内容**整段备份到 `/var/lib/platypux/efidb/db-<时间>.bin`，用 `sudo tools/efidb.py restore <文件>` 打回去，属性一起恢复。
- 整机撤掉：`sudo make sign-remove`，见下面的「从本机卸掉」。

`db` 写坏的结果是固件拒绝一切引导项，只能进固件设置重置密钥。所以写之前一定先备份，`--dry-run` 也会把完整的条目增删清单打出来。

### 选项

| 选项 | 默认 | 作用 |
| --- | --- | --- |
| `--esp <dir>` | 自动找 `/boot/efi`、`/efi`、`/boot` | ESP 挂载点 |
| `--dir <name>` | `Platypux` | ESP 上的安装目录名 |
| `--old <name>` | `PlatypuxBoot platypuxboot` | 要退休的旧目录/文件名，可重复 |
| `--no-enroll` | — | 只装文件，不往 db 里加证书 |
| `--no-drop` | — | 不动 db 里已有的旧证书 |
| `--boot-entry` | `make sign-install` 会传 | 用 `efibootmgr` 复用/新建指向新文件的启动项，并置顶 `BootOrder` |
| `--dry-run` | — | 只打印计划 |

`make sign-install` / `sign-install-dry` 都会带上 `--boot-entry`；`sign-install-files`（配合 `db-esl` 用）不带，它只碰 ESP 上的文件。

`tests/sign-local.sh` 用临时 ESP 和临时 efivars 把上面每条路径都走一遍，不需要 root，也不会碰本机固件。

## 从本机卸掉

`make sign-remove` 是 `sign-install` 的逆操作，按顺序做三件事：

1. `$ESP/EFI/Platypux/` 整个目录挪到 `EFI/.platypux-removed-<时间>/`（`--purge` 则直接删掉）；
2. 删掉 `efibootmgr` 里设备路径指向 `\EFI\Platypux\` 的启动项；
3. 从固件 `db` 删掉签名证书——先按指纹精确匹配，`keys/db.crt` 不在了才退回按 subject 含 `Platypux` 匹配。

```sh
make sign-remove-dry           # 先看会做什么
sudo make sign-remove
```

顺序是文件 → 启动项 → 证书，和安装相反。中途失败时希望留下的是"没有引导器"，而不是"引导器还在、签它的证书没了"——后者在 Secure Boot 开着时既起不来也看不出原因。

启动项只比对设备路径那一段，不认描述文字：`Boot0042* Platypux` 这种名字是 `efibootmgr -c -L` 随手起的，改了就对不上；设备路径才是固件真正会去执行的东西。`\EFI\Platypux\` 和 `\EFI\PlatypuxBoot\` 是两个目录，前缀相同的启动项不会被连带删掉。

`remove` 不要求 `keys/db.crt` 存在，密钥丢了也能把机器上的东西撤掉；但它也不删 `keys/`，私钥删掉就找不回来了，这一步留给人。`SecureBoot=1` 时会提醒：证书没了之后，被退休的那份二进制固件不再接受，要恢复得重新 enroll。

| 选项 | 默认 | 作用 |
| --- | --- | --- |
| `--esp <dir>` | 自动找 | ESP 挂载点 |
| `--dir <name>` | `Platypux` | ESP 上的安装目录名 |
| `--keep-files` | — | 只删证书，ESP 上的文件和启动项都留着 |
| `--keep-cert` | — | 只删文件，`db` 不动 |
| `--keep-boot-entry` | — | 不动 `efibootmgr` 的启动项（`--keep-files` 已隐含） |
| `--purge` | — | 直接删目录，不留下 `.platypux-removed-*` |
| `--kek-key` / `--kek-cert` | — | `SetupMode=0` 时写 `db` 用 |
| `--dry-run` | — | 只打印计划 |

`tests/sign-local.sh` 同样覆盖卸载：目录退休、启动项清理、`--keep-files`/`--keep-cert`/`--purge`/`--dry-run`、以及密钥丢失时按主题兜底。里面的 `efibootmgr` 是一份假实现，日志记在临时目录，真机上跑不会动到别人的启动项。

## 在 QEMU 里验

`tests/secureboot.sh` 把整个流程跑一遍：造密钥、带信任表重编、做 FAT 镜像、签内核、用 OVMF 的 secboot 固件启动，然后按日志判断五种结果。没有 `/dev/kvm` 也能跑（TCG 慢一点），全部用例约两分钟：

```sh
tests/secureboot.sh
```

覆盖的用例和判据：

| 用例 | 期望 |
| --- | --- |
| 未签名内核 + `verify=auto` | `unsigned, allowed`，随后正常启动 |
| 已签名内核 + `verify=auto` | `ok, detached cert ...`，正常启动 |
| 改一个字节 | `signature does not match the file` + `System halted` |
| 未签名内核 + `verify=on` | `no signature, refusing to boot` + `System halted` |
| 追加签名的模块 + `verify=on` | `ok, appended cert ...`，内核带模块启动 |

真机上开 Secure Boot 之前，`OVMF_VARS.fd` 里得先有 `PK`/`KEK`/`db`，否则固件一直停在 setup mode，第二道门永远不会进 `enforce`。enroll 可以用 `virt-fw-vars`（`python3-virt-firmware`）：

```sh
cp /usr/share/OVMF/OVMF_VARS.fd vars.fd
virt-fw-vars --input vars.fd --output vars-sb.fd \
    --set-pk 0x1 ca.crt ca.key --add-kek 0x1 ca.crt ca.key \
    --add-db 0x1 db.crt
qemu-system-x86_64 -machine q35 \
    -drive if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE.secboot.fd \
    -drive if=pflash,format=raw,file=vars-sb.fd \
    -drive file=disk.img,format=raw,if=virtio -nographic
```

没有 `virt-fw-vars` 就在固件设置界面里手动 enroll（`Device Manager → Secure Boot Configuration`）。enroll 完成后 `SecureBoot` 变成 1，`verify=auto` 自动切到 `enforce`，日志第一行会变成 `Secure Boot: on, setup mode: off, verify: enforce`。

## 排查

| 日志 | 含义 |
| --- | --- |
| `no signature, refusing to boot` | `enforce` 下没找到 `.sig`，也没找到尾部追加签名 |
| `signing certificate is not in the trusted list` | 签名用的证书不在 `keys/trusted.sha256` 里，或者换了证书没重编 |
| `signature does not match the file` | 内容被改过、签名与文件不是一对，或者 signedAttrs 的 `messageDigest` 对不上 |
| `unsupported digest algorithm (need SHA-256)` | 用了 `-md sha512` 之类；换 `-md sha256` |
| `unsupported key (need RSA-2048)` | 签名算法不是 RSA PKCS#1 v1.5，或者模数不是 2048 位 |
| `image carries an appended signature, use a detached .sig` | 给内核用了 `append`，改用 `sign` |
| `appended signature trailer is inconsistent` | 尾部魔数在，但 `sig_len` 立不住（文件被截断或拼接） |
| `signature blob is not valid DER` | `.sig` 不是 PKCS#7 DER（比如存成了 PEM） |
| `efidb: cannot write db-…: Permission denied` | `db` 带 `immutable` 标志且清不掉，或固件要求认证写入；见「写 db 的前提」 |
| `efidb: cannot write db-…: Invalid argument` | 固件不认裸写（AMI 在 `SetupMode=1` 也会这样），或者属性位不对；`efidb` 会自动补认证信封重试，仍失败就 `sudo tools/efidb.py probe` |
| `plain write refused, retrying with an authentication header` | 该固件只收带 `EFI_VARIABLE_AUTHENTICATION_2` 的写；重试还失败说明连信封也拒，看下面一条 |
| `probe: verdict: the firmware refuses even a throwaway variable` | NVRAM 写被整体锁死，跟 `db` 格式无关；先解决固件侧的锁 |
| `efidb: db does not exist while SetupMode=0` | 密钥被清了一半（`PK` 还在、`db` 没了）。回固件设置恢复或清除密钥，别硬写 |
| `db does not exist yet, a new variable will be created` | 不是错误：清过密钥的机器第一次 enroll 会现场建 `db`；见「机器上一个密钥都没有」 |
| `wrote N bytes to db-… but read back M` | 固件接受了写入又把它截断（常见于超过 `db` 容量上限），把刚备份的旧内容 `restore` 回去 |

## 限制

- 模块签名只覆盖"引导器装进内存的那份字节"。如果内核自己也验模块签名（Linux 就是这样），追加签名会被再验一次，两边信任表要一致；换成旁挂签名，内核就看不到签名了，得关掉内核侧的 `CONFIG_MODULE_SIG_FORCE` 或改用追加布局。
- 只验 RSA-2048。PSS 和 ECDSA 明确拒绝，而不是"尽力一试"——算错了公钥运算只会得到无意义的通过/失败，不如早早拒绝。
- initrd 建议用旁挂签名。追加签名写进 cpio 尾部，压缩流解析器多数会报 junk 而失败。
- 没有度量启动。想做 TPM 记录，需要在 `exit_boot_services` 之前扩展 PCR，那属于另一套东西。
