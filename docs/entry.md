# 入口与全局状态

固件把控制权交给引导器时，先进入 `asm/<arch>/start.S` 的 `_start`，由它清 BSS、做自重定位，再调用 Rust 的 `efi_main`。这一篇讲这条路径上的约定、`efi_main` 里各步骤为什么按现在的顺序执行、几个全局固件对象怎么存放，以及日志和停机怎么走。

## efi_main 的签名

```rust
#[no_mangle]
pub extern "C" fn efi_main(image: EfiHandle, system_table: *mut EfiSystemTable) -> EfiStatus
```

`EfiHandle` 是 `*mut c_void`，`EfiStatus` 是 `usize`（对应 UEFI 的 `EFI_STATUS`，64 位平台就是 64 位无符号整数）。返回 0 表示成功，最高位置 1 表示错误，判定统一走 `efi::failed`，不要自己拿返回值去和 0 比大小。

参数不是 Rust 运行时准备的，而是 `_start` 手工放进寄存器的：

- x86_64：固件按 Microsoft x64 约定调用 PE 入口，ImageHandle 在 `rcx`、SystemTable 在 `rdx`。`start.S` 先保存被调用者保存寄存器，把这两个值挪到 `r12/r13`，清 `.bss`，处理 `.rela.dyn` 里的 `R_X86_64_RELATIVE` / `R_X86_64_64`，最后放进 `rdi/rsi` 再 `call efi_main`。这一步是必须的，因为 Rust 的 `extern "C"` 在 x86_64 上是 SysV 约定，参数寄存器与固件不同。
- riscv64：UEFI 的 LP64 约定和 Rust 的 C ABI 一致，`a0/a1` 就是前两个参数。`start.S` 仍先存到 `s0/s1`，因为中间清 BSS 和重定位会用到这些寄存器。

`_start` 依赖“镜像以 0 为基址链接、`_start` 固定在 0x1000”这个前提（`link/x86_64.ld` 里有 `ASSERT(_start == 0x1000)`），用 `_start` 的运行时地址减去 0x1000 得到加载偏移。清 BSS 发生在调用 `efi_main` 之前，所以所有 `SyncCell` 静态量在进入 Rust 时确实是零值。重定位也发生在之前，静态数据里的指针已经指向真实运行地址。

正常情况下 `efi_main` 不会返回：加载成功会跳进内核，失败会 `halt`。真返回了，状态码放在返回寄存器里，`_start` 恢复寄存器后 `ret` 回固件。

## staticlib 和最终链接带来的约束

Cargo 只把 Rust 部分编成 `staticlib`（`libbootloader.a`），Makefile 再把 `asm/pe.S`、`asm/<arch>/start.S`（x86_64 还有 `asm/x86_64/jump.S`）的目标文件和这个归档一起用 `ld.lld` 链接成 PIE ELF，最后 `objcopy` 成 `BOOTX64.EFI` / `BOOTRISCV64.EFI`。链接参数里有 `--image-base=0`、`--gc-sections`、`--no-undefined`、`-Bsymbolic`。

这些事实直接约束入口怎么写：

- 符号名必须精确。汇编里是 `call efi_main`，Rust 侧就必须是 `#[no_mangle] pub extern "C" fn efi_main`。名字被 mangle 或者可见性不对，链接阶段就会因为 `--no-undefined` 失败，而不是运行到一半才出错。
- 没有语言运行时。没有 `main`、没有 `.init_array` 构造函数、没有 `std`、没有全局分配器，也没有 unwind 表（`panic=abort`）。整个 crate 是 `#![no_std]`，只能用 `core`。需要堆就得显式调 UEFI 的池/页分配。
- `--gc-sections` 会回收从 `efi_main` 不可达的代码。靠“放在某个段里就会被保留”的想法不成立，只有链接脚本里显式 `KEEP` 的段才安全（PE 头、重定位目录用的占位段都是这么处理的）。
- 镜像是 PIC。所有静态数据中的指针都会生成 `R_*_RELATIVE`，由 `_start` 在 Rust 代码跑起来之前修好。含指针的只读数据（`.data.rel.ro`）被链接脚本放进可写的 `.data`，因为自举时要就地改写。新增全局表时不用手工登记重定位，但不要把带指针的静态量硬塞进真正的只读段。

## 全局固件对象

`src/lib.rs` 顶部有四个静态量：

```rust
static IMAGE_HANDLE: SyncCell<EfiHandle>;
static ST: SyncCell<*mut EfiSystemTable>;
static BS: SyncCell<*mut EfiBootServices>;
static RT: SyncCell<*mut EfiRuntimeServices>;
```

含义分别是：本镜像的 handle（`ExitBootServices`、查询 `LoadedImage`、`HandleProtocol` 都要用）、系统表（配置表 RSDP/SMBIOS/DTB 从它的 `configuration_table` 里找）、启动服务表（分配、协议查找、文件、GOP、看门狗）、运行时服务表（`arch::reboot` 会用它调 `ResetSystem`，当前启动流程没有调用）。它们在 `efi_main` 一开始写入，之后不再变化，其余模块通过 `image_handle()`、`st()`、`bs()`、`rt()` 读取；`boot_services()` 额外把指针转成 `Option<&'static EfiBootServices>`，指针为空时返回 `None`。

放全局而不是层层传参，是因为 `console`、`gop`、`tables`、`fs`、`memory` 的实现都要用，穿透五六个函数签名只会增加噪音。代价是这些函数的隐含前提变成“`efi_main` 已经跑过前半段”。

`SyncCell` 是 `UnsafeCell<T>` 加一个 `unsafe impl Sync`。引导器全程只有一个 CPU 上下文，固件回调是同步的，也不注册中断处理程序，所以用普通读写就够。`load`/`store` 只对 `Copy` 类型开放，`as_mut` 需要调用方自己保证没有别名引用。不用 `static mut` 是为了避开引用规则、也让“这里有全局可变状态”在类型上显式；不用原子是因为没有并发读者，原子操作只会白白引入锁前缀。这个安全性完全建立在“单线程”假设上，将来如果在中断或多核里碰这些单元，就会变成真实的数据竞争。

## 输出：kprint! 与 fatal!

```rust
kprint!("Framebuffer: {}x{}, {} bpp, {} bytes/line\n", fb.width, fb.height, fb.bpp, fb.pitch);
```

`kprint!` 每次构造一个 `console::Writer`，把 `format_args!` 交给 `core::fmt`，写失败直接忽略。它不缓冲、不自动换行；`\n` 由 `console::puts` 展开成 CRLF。若 ConOut 还没初始化（`console::init` 之前）或固件没给 `con_out`，输出会被静默丢弃，不会报错。

`fatal!` 是“打印后停机”，不是 Rust 的 panic：

```rust
fatal!("cannot load kernel: {}", path);
```

它依次打印 `*** PANIC: `、格式化消息、`System halted.`，然后调用 `arch::halt()`。展开结果的类型是 `!`，所以可以直接放在 `match` 分支、`let ... else` 或任何需要值的位置。它不带源码位置，适合“已经知道上下文、只想立刻停”的错误。

一个容易忽略的顺序问题：`efi_main` 在 `system_table` 为空时直接返回 `EFI_INVALID_PARAMETER`，此时控制台尚未初始化，后面无论 `kprint!` 还是 `fatal!` 都不会有可见输出。启动早期的诊断只能靠固件自己的行为，不能指望屏幕。

## panic 走哪条路

```rust
#[panic_handler]
fn panic_handler(info: &PanicInfo) -> ! {
    kprint!("\n*** PANIC: {}\nSystem halted.\n", info);
    arch::halt()
}
```

`unwrap`、数组越界、显式 `panic!`、调试断言最终都到这里。`profile.release` 和 rustflags 都设了 `panic=abort`，所以没有栈展开，也没有 `eh_personality`；`PanicInfo` 的 `Display` 会带上消息和位置。和 `fatal!` 的区别只是入口不同：`fatal!` 是主动调用、无位置信息；panic 是语言层触发、有位置信息。两者都不尝试重启、不打印回溯，直接停机。

## 初始化顺序

`efi_main` 里的调用顺序不是随意排的：

1. 存 `IMAGE_HANDLE`、`ST`，检查系统表非空，再取 `BS`、`RT`。后面所有步骤都依赖这四个值。
2. `console::init`。之后才有日志可看，越早越好。
3. `gop::init`。只需要 `LocateProtocol`，查询 framebuffer 元数据；失败也只是让内核拿不到显示信息，不影响启动。
4. `tables::init`。必须在 `arch::init` 之前：RISC-V 的 `rng_init` 要读 DTB 或 ACPI 里的 ISA 字符串来判断有没有 Zkr，顺序反了就只能得出“没有随机源”的结论。
5. `arch::init`。x86_64 读 CPUID 判断 RDRAND；riscv64 做 Zkr 探测（会临时安装 trap 处理程序处理非法指令）。
6. 关看门狗。`SetWatchdogTimer(0, 0, 0, NULL)` 是 UEFI 规定的禁用写法。菜单会停下来等按键，不关的话固件可能几分钟后自己复位。
7. 清屏、打印版本和架构、打印 framebuffer 参数。这些是给人看的，放在耗时操作之前。
8. `fs::init`。走本镜像的 `LoadedImage` → `device_handle` → `SimpleFileSystem` → `OpenVolume`。返回值被忽略；失败时后面的 `config::load()` 找不到 `boot.cfg`，会打印提示后回到 `efi_main`。
9. `proto::boot_main`。读配置、显示菜单、按协议加载内核。成功路径直接跳转，不返回。
10. 走到这里说明没有可用条目，打印 `No bootable entry found.` 后停机。

文件读取、池/页分配、协议查找这些调用最晚在第 9 步内部结束；`exit_boot_services` 返回之后这些能力就没了。

## 最后跳内核前的 halt

`arch::halt()` 在 x86_64 上是关中断后 `hlt` 死循环，在 riscv64 上是清 `sstatus.SIE` 后 `wfi` 死循环，都不返回。它用于两类场合：启动流程走完却没有可引导条目；以及 `fatal!`/panic。成功跳内核的路径不会经过它——`native::boot` 等在 `exit_boot_services` 之后直接用架构代码切页表跳转。halt 之后没有任何恢复逻辑，也不尝试 `ResetSystem`；要重启只能断电或另走 `arch::reboot()`。
