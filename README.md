# Platypux-Boot

PlatypuxOS 的 UEFI 引导器，Rust

## 分工

```
        Cargo                          Makefile
┌──────────────────────┐      ┌──────────────────────────────────┐
│ src/**/*.rs          │      │ asm/**/*.S  ──clang──>  .o       │
│   ↓ cargo build      │      │        ↓                          │
│ bootloader-<arch>.a  │─────>│ ld.lld -T link/<arch>.ld         │
└──────────────────────┘      │        ↓                          │
   staticlib                  │ platypux-boot.elf                 │
                              │        ↓ llvm-objcopy -O binary   │
                              │ BOOTX64.EFI / BOOTRISCV64.EFI     │
                              └──────────────────────────────────┘
```

Cargo 只管 Rust 主体，产出 **staticlib**；Makefile 把汇编桩编译成 `.o`，再和
静态库一起链接成地址 0 的 PIE ELF，最后剥成 PE32+ 镜像。

## 产物

| 路径 | 内容 |
| --- | --- |
| `build-x86/bootloader-x86_64.a` | x86_64 Rust 主体（staticlib） |
| `build-x86/BOOTX64.EFI` | x86_64 UEFI 应用 |
| `build-rv/bootloader-riscv64.a` | riscv64 Rust 主体（staticlib） |
| `build-rv/BOOTRISCV64.EFI` | riscv64 UEFI 应用 |
| `build-x86/bios.bin` | 512×4 字节 legacy BIOS 引导扇区（混合 ISO 用） |

## 显示

引导器不用固件的 ConOut，自己往帧缓冲里画字：按**角色**装三份字体——拉丁
（Adwaita Mono）、CJK（Noto Sans Mono CJK，支持 CFF1 与 CFF2 可变字体）、
emoji（Noto Emoji）——菜单、边框、中文、符号就都由它自己渲染，字号按像素
指定，带抗锯齿。GOP 显存的缓存属性会从 UC 改成 write-combining，一整屏的
重绘才不至于慢到拖垮倒计时的节奏。

物理机走固件 GOP；`-device virtio-gpu-pci` 这类不给 GOP 的设备由**自带的
virtio-gpu 驱动**接管（PCI 枚举 → virtqueue → 2D 资源 → transfer/flush），
它的显存是客户机普通内存，天然 WB，跳过 WC 改造。`gpu = auto/gop/virtio`
可以指定后端，默认自动。

找不到字体、或者显示后端都拿不到时**退回固件 ConOut**，启动照常。启动后会
打一行
`Display: <字体> [face/上限] <列>x<行> cells of <格宽>x<格高> px, ..., backend=, fb=`
和 `fallback: cjk=... emoji=...`，真机排障先看这句。

```ini
font = /boot/font.ttf            # 拉丁；不写按默认路径找
font_cjk = /boot/font-cjk.ttc    # 中文；不写按默认路径找
font_emoji = /boot/font-emoji.ttf
font_cjk_face = 2  # TTC 集合里的第几份，Noto 的第 2 份是简体
font_size = 16     # em 的像素高度
gpu = virtio       # auto / gop / virtio
```

细节见 `docs/term.md`、`docs/efi.md`。

## 构建

```sh
make            # 两个架构都构建
make x86        # 只构建 x86_64
make rv         # 只构建 riscv64
make lib        # 只产出两个 staticlib
make bios       # legacy BIOS 扇区
make keys       # 生成签名密钥并刷新 keys/trusted.sha256
make sign       # 用 sbsign 给两个 EFI 产物签名（*-signed.EFI）
make sign-install-dry  # 预览装到本机会做什么，不写盘
sudo make sign-install # 装到本机：ESP + 固件 db + efibootmgr 启动项，退休旧的 PlatypuxBoot
make sign-remove-dry   # 预览卸载会做什么
sudo make sign-remove  # 从本机撤掉：退休目录、删启动项、删 db 证书
make sign-factory-keys-dry # 预览：机器上没有 PK 时装回固件出厂密钥
sudo make sign-factory-keys # 装回 PK/KEK/dbx，之后才可能打开 Secure Boot
make db-esl     # 生成 keys/db.dbx（EFI Signature List），给固件设置页"从文件载入"
sudo make sign-install-files # 只拷 EFI 进 ESP，不写固件变量（配合 db-esl）
make env        # 打印工具链版本
make clean
```

工具链：`rustc`/`cargo`、`clang`（含 `x86_64-unknown-none-elf` 与
`riscv64-unknown-elf` 后端）、`ld.lld`、`llvm-objcopy`。
Rust 目标为 `x86_64-unknown-none` 与 `riscv64imac-unknown-none-elf`。

命令行可覆盖：`make CC=clang-19 LD=ld.lld OBJCOPY=llvm-objcopy`。

`.cargo/config.toml` 里 `build.target` 默认指向 `x86_64-unknown-none`，
所以 `cargo build` / `cargo clippy` 直接用宿主三元组也不会掉进
“unwinding panics are not supported without std”。查 riscv64 侧代码要显式给目标：

```sh
cargo clippy
cargo clippy --target riscv64imac-unknown-none-elf
cargo fmt --check
```

`src/` 按 rustfmt 默认风格排版（没有 `rustfmt.toml`，宽度 100），提交前跑一次
`cargo fmt` 即可；`asm/`、`include/`、`tests/` 下的汇编与 C 不归它管。

## 增量编译

三层缓存，任一层没变化都不会往下走：

1. **Rust 层** — `build-<arch>/.rust.stamp` 依赖全部 `src/**/*.rs`、
   `Cargo.toml`、`Cargo.lock`、`.cargo/config.toml`。这些没变就不调用 cargo
   （cargo 内部还有自己的 fingerprint 增量）。
2. **归档层** — 把 staticlib 拷出来前先 `cmp`；内容一致就不动 mtime，
   避免"源改了但产物没变"导致下游无谓重链接。
3. **链接层** — `.o` / `.a` / `link/*.ld` 任一更新才重新 link，ELF 更新才重新
   `objcopy`。汇编规则把 `Makefile` 本身列为依赖，改汇编选项会全量重编。

所以无改动时 `make` 完全静默；只改 `asm/riscv64/start.S` 只会重编那一个 `.o`
并重链 riscv64，x86_64 一个字节都不动。

## AP 启动测试

`tests/ap/` 是一个不依赖内核的最小载荷，用来验证 `PB_REQUEST_AP_START`：它在请求区放一条
AP 启动请求，入口函数打印自己的 cpu 序号和 hartid，读完响应再打一行计数。

```sh
make -C tests/ap all     # 产出 build-x86/ap-test.elf 与 build-rv/ap-test.elf
```

把对应产物装进 FAT 镜像当 `/boot/platypux-kernel.elf`，连同 `tests/ap/boot.cfg` 一起，
用 `-smp 4` 起 QEMU。判据是 `ap-test: cpus=3 started=3 failed=0 bsp_cpu=0`，之后三个 AP
按序号打印 `AP cpu=1/2/3 ...`。载荷自己也演示了入口必须先等 BSP 放行。完整流程见
`docs/ap-start.md`。

## 安全启动与镜像签名

引导器在加载内核、initrd、device tree、模块之前都会验一遍签名，格式跟 Linux 一致
（PKCS#7 SignedData，SHA-256 + RSA-2048 PKCS#1 v1.5），签名可以旁挂成 `<file>.sig`，
模块也可以用 `sign-file` 的尾部追加布局。信任锚是编译进镜像的证书指纹表
`keys/trusted.sha256`，换钥必须重编。

```sh
make keys                                # CA + 签名证书，写 keys/
tools/sign.sh sign  out/kernel.elf       # 生成 out/kernel.elf.sig
tools/sign.sh append out/driver.mod      # Linux 模块布局
make sign                                # sbsign 签 EFI 产物
tests/secureboot.sh                      # OVMF 下端到端验证五种结果
```

策略由 `boot.cfg` 的 `verify` 决定：`auto` 跟随固件 `SecureBoot`（开着就强制、关着就
"有签名必须验过"），`on` 永远强制，`off` 不验。细节见 `docs/secureboot.md`。

## 目录

```
asm/pe.S              手工构造的 PE32+ 头（两个架构共用，机器码由预处理选择）
asm/x86_64/start.S    x86_64 入口：取 ImageHandle/ST，处理 .rela.dyn 自重定位
asm/x86_64/jump.S     arch_x86_64_jump / arch_enter_32bit（native 与 multiboot2 用）
asm/x86_64/bios.S     legacy BIOS 跳板
asm/x86_64/ap_trampoline.S  AP 跳板：0x8000 起，实模式 → 长模式，跳 entry
asm/riscv64/start.S   riscv64 入口：同上，另含 zkr seed CSR 探测 trampoline
asm/riscv64/ap_trampoline.S  AP 跳板：切 satp 后跳 entry
link/x86_64.ld        地址 0 的 PIE 布局，_start == 0x1000
link/riscv64.ld       同上（riscv64）
link/bios-x86_64.ld   0x7C00 布局
src/lib.rs            efi_main 入口、全局状态、kprint!/fatal!、panic handler
src/efi/              UEFI 绑定：boot services、ConOut、文件协议、GOP、配置表
src/pb.rs             一行 include!，把 include/pb.rs 并进 crate
include/pb.h          原生引导协议 ABI（C 侧唯一契约）
include/pb.rs         同一份 ABI 的 Rust 表达，可被其他 crate include!
src/config.rs         boot.cfg 解析
src/crypto.rs         SHA-256（流式）与 RSA-2048 PKCS#1 v1.5 验签，无外部依赖
src/der.rs            够走 PKCS#7 的最小 DER 读取器
src/pkcs7.rs          SignedData 解析与验签（含 signedAttrs 两条路径）
src/module_sig.rs     Linux 模块签名的尾部布局（魔数 + struct module_signature）
src/keys.rs           内置信任表：证书指纹解析与比对
src/secureboot.rs     SecureBoot/SetupMode 变量、verify 策略
src/verify.rs         按文件验签的闸门，三种协议共用
src/menu.rs           启动菜单 + 命令行编辑
src/term.rs           帧缓冲终端：三角色字体、等宽网格、字形缓存、滚动、直接写像素
src/font/mod.rs       TTC/TTF 解析：sfnt 表目录、cmap、hmtx、glyf 轮廓
src/font/raster.rs    轮廓扁平化 + 扫描线抗锯齿，输出覆盖率位图
src/font/cff.rs       CFF1/CFF2 结构与 Type 2 charstring 解释器（中文 TTC 必需）
src/elf.rs            ELF 加载、高半区放置、PIE 重定位
src/acpi.rs           ACPI 表查找与字节序读取（两个架构共用）
src/arch/             页表构建（4/5 级、Sv39/48/57）、KASLR、跳转、halt/reboot
src/arch/x86_64_smp.rs   MADT 枚举、INIT-SIPI-SIPI、0x8000 跳板
src/arch/riscv64_smp.rs  RHCT 枚举、SBI HSM hart_start、物理跳板页
src/proto/native.rs   原生协议：request/response patch、KASLR、页表、跳转
src/proto/multiboot2.rs  multiboot2（仅 x86_64，32 位保护模式交接）
src/proto/linux.rs    Linux bzImage（x86_64）/ Image + FDT（riscv64）
src/proto/chainload.rs  把控制权交给另一个 .EFI（Windows Boot Manager 之类）
src/efi/image.rs     LoadImage / StartImage，拼设备路径
src/efi/pci.rs       EFI_PCI_IO_PROTOCOL 配置空间访问（virtio-gpu 用）
src/efi/virtio.rs    自带的 virtio-gpu 驱动：virtqueue、2D 资源、transfer/flush
src/efi/display.rs   显示后端选择：GOP 还是 virtio-gpu
tests/ap/             AP 启动测试载荷（freestanding C，两架构共用）
tests/secureboot.sh   端到端验签测试：造镜像、签名、OVMF 启动、查日志
tests/sign-local.sh   本机安装/卸载测试：临时 ESP + 临时 efivars + 假 efibootmgr
tests/chainload.sh    链式加载与 Windows 自动扫描：OVMF 里真启一遍，查日志
tests/fontrender.sh   字体/光栅化回归：宿主侧渲染固定字符集，比对包围盒与前进宽度
tests/fbconsole.sh    帧缓冲终端端到端：QEMU 抓屏，逐像素断言有字、多行、不止半帧
tools/sign.sh         密钥生成、镜像/模块/EFI 签名、信任表刷新、本机安装与卸载
tools/efidb.py        读写固件 db：列条目、enroll、按 subject/指纹删旧证书、备份还原、装回出厂 PK/KEK、
                      探测固件可写范围、拼/拆 EFI Signature List（esl / dump）
tools/*-selftest.sh   宿主机自测：crypto（SHA-256/RSA）、pkcs7/module_sig、efidb
keys/trusted.sha256   编译期信任锚（只提交指纹，私钥与证书不入库）
```

## 文档

源码不写注释，说明都在 `docs/` 下，按模块对应：

| 文件 | 内容 |
| --- | --- |
| `docs/entry.md` | 入口路径、staticlib 带来的约束、全局固件对象、kprint!/fatal!、panic、初始化顺序 |
| `docs/efi.md` | UEFI 类型与调用约定、控制台、内存映射与分配、文件协议、GOP、PCI 配置空间、自带 virtio-gpu 驱动、配置表 |
| `docs/pb.md` | 原生引导协议的三段式请求区、各 request/response 字段、KASLR 信息、内核侧用法 |
| `docs/ap-start.md` | AP 启动请求的两阶段分工、两架构跳板、寄存器与栈约定、计数与失败语义、限制 |
| `docs/config.md` | boot.cfg 语法与字段、CString 定长规则、解析失败处理 |
| `docs/secureboot.md` | 签名格式（旁挂/追加）、接受面、signedAttrs 两条路径、verify 策略、工具链、QEMU 验证、排查 |
| `docs/menu.md` | 菜单交互、EditBuf 编辑键、超时与重绘 |
| `docs/term.md` | 帧缓冲终端：三角色字体、TTC/CFF/CFF2 字形、Type 2 解释器的坑、抗锯齿光栅化、等宽网格、write-combining、抓屏测试 |
| `docs/elf.md` | Elf 加载的三种方式、段权限、relocate_pie |
| `docs/asm.md` | PE 头与假重定位目录、两个入口桩、jump/enter_32bit、BIOS 扇区、链接脚本布局 |
| `docs/arch-x86_64.md` | 页表位数选择、W^X、PmParams、jump 与随机数 |
| `docs/arch-riscv64.md` | Sv39/48/57、satp 设置、Zkr 探测、hartid |
| `docs/proto-native.md` | native 协议完整流程 |
| `docs/proto-multiboot2.md` | multiboot2 的加载规则与 tag |
| `docs/proto-linux.md` | bzImage / RISC-V Image + FDT 交接 |


## 与内核对接

内核只需要 `pb.h`（ABI 契约）。本目录的 `include/pb.h` 与 `include/pb.rs`
是同一份定义的两个语言版本，`src/pb.rs` 直接 `include!` 后者，只有一处来源。
`Kernel/Makefile` 的 `PB_INCLUDE` 在本目录有 `include/pb.h` 时优先用它，
否则回退到 `../Bootloader/include`。

## 实现要点

- **ImageBase = 0 的 PIE**：PE 头里所有引用链接期符号的字段都直接写 RVA，
  镜像内容与加载基址无关；真正的重定位由入口代码遍历 `.rela.dyn`
  （`R_X86_64_RELATIVE` / `R_RISCV_RELATIVE`）就地完成。
- **假重定位目录**：`asm/pe.S` 里放一个只含 `IMAGE_REL_BASED_ABSOLUTE` 的
  12 字节块，满足固件"可重定位镜像"检查但实际不移动任何字节。这个段没有
  符号引用，**链接脚本里必须 `KEEP(*(.dummy_reloc))`**，否则 `--gc-sections`
  会把它回收掉，重定位目录就指到真实 `.rodata` 上，固件直接报 `Load Error`。
- **`.data.rel.ro*` 放进可写 `.data`**：自举重定位要就地改写其中的指针。
- **严格 W^X**：内核映射的只读段不带写权限，代码段不带写权限。

## 许可证

本项目以 Apache License 2.0 发布，全文见 `LICENSE`，
各源文件头的 `SPDX-License-Identifier: Apache-2.0` 是对应的简写形式。
Cargo 的 `license` 字段已设为 `Apache-2.0`。
