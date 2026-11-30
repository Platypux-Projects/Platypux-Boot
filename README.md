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

## 构建

```sh
make            # 两个架构都构建
make x86        # 只构建 x86_64
make rv         # 只构建 riscv64
make lib        # 只产出两个 staticlib
make bios       # legacy BIOS 扇区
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
src/menu.rs           启动菜单 + 命令行编辑
src/elf.rs            ELF 加载、高半区放置、PIE 重定位
src/acpi.rs           ACPI 表查找与字节序读取（两个架构共用）
src/arch/             页表构建（4/5 级、Sv39/48/57）、KASLR、跳转、halt/reboot
src/arch/x86_64_smp.rs   MADT 枚举、INIT-SIPI-SIPI、0x8000 跳板
src/arch/riscv64_smp.rs  RHCT 枚举、SBI HSM hart_start、物理跳板页
src/proto/native.rs   原生协议：request/response patch、KASLR、页表、跳转
src/proto/multiboot2.rs  multiboot2（仅 x86_64，32 位保护模式交接）
src/proto/linux.rs    Linux bzImage（x86_64）/ Image + FDT（riscv64）
tests/ap/             AP 启动测试载荷（freestanding C，两架构共用）
```

## 文档

源码不写注释，说明都在 `docs/` 下，按模块对应：

| 文件 | 内容 |
| --- | --- |
| `docs/entry.md` | 入口路径、staticlib 带来的约束、全局固件对象、kprint!/fatal!、panic、初始化顺序 |
| `docs/efi.md` | UEFI 类型与调用约定、控制台、内存映射与分配、文件协议、GOP、配置表 |
| `docs/pb.md` | 原生引导协议的三段式请求区、各 request/response 字段、KASLR 信息、内核侧用法 |
| `docs/ap-start.md` | AP 启动请求的两阶段分工、两架构跳板、寄存器与栈约定、计数与失败语义、限制 |
| `docs/config.md` | boot.cfg 语法与字段、CString 定长规则、解析失败处理 |
| `docs/menu.md` | 菜单交互、EditBuf 编辑键、超时与重绘 |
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
