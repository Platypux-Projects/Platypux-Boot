# x86_64 架构层

`src/arch/x86_64.rs` 负责三件事：决定用几级页表、把内核镜像和引导器自身映射进去、最后把 CPU 交出去。它由 native 协议在退出 Boot Services 前后调用，`multiboot2` 和 32 位 Linux 路径还会用到这里的 `arch_enter_32bit`。`src/arch/mod.rs` 只按 `target_arch` 把 `init`、`rng_available`、`random_u64`、`high_half_base`、`halt`、`reboot`、`boot_hartid` 转发过来，没有别的逻辑。

这里的 `bits` 一律指虚拟地址位宽，不是页表级数：48 对应 4 级，57 对应 5 级。构建出来的页表都是物理地址，调用方直接把返回值当 CR3 用。页表页通过 UEFI `AllocatePages` 分配且从不释放，所以必须在 `exit_boot_services()` 之前调用 `build_page_tables`，native 路径正是这个顺序。

## 页表位宽：select_bits

```rust
pub fn select_bits(requested: u8) -> u8
```

先读 CR4，第 12 位是 LA57。置位说明固件已经开了 5 级分页，当前位宽是 57，否则是 48。`requested == 0` 表示跟固件走，直接返回当前值。

请求 39 会直接 `fatal!`，因为长模式没有 39 位分页这种东西，别把它和 4 级页表的 48 位虚拟地址搞混。请求 57 但 CR4.LA57 没开也会 `fatal!`，固件没开的 5 级分页引导器没法自己补。其余情况（比如当前 57、请求 48）返回当前值：分页已经开着的时候没法把 5 级退回 4 级，所以请求只能被“抬高”，不能被满足成降级。

这个函数不做内核地址是否放得下的检查，x86 侧的检查放在 `build_page_tables` 里的 `canonical` 判断。

## 页表项标志与严格 W^X

用到的标志只有 `P`(0x001)、`W`(0x002)、`PS`(0x080) 和最高位 `NX`(bit 63)，地址掩码 4K 页取 bit 12..51，2M 页取 bit 21..51。所有条目都不设 U/S 位，也就是全部是内核态映射。

`table_next` 在中间层缺表时分配一页并写成 `P|W`，`pd_split` 遇到 2M 叶子会新分配一张 PT，把原叶子的 `P/W/NX` 原样下放，再把父项改成指向新表。`map_2m` 直接写 `PS` 叶子。`map_4k` 的遍历条件 `while sh > 21` 意味着 4 级时走 PML4、PDPT，5 级时多走一层 PML5，最后都停在 PD 层。

严格 W^X 落实在两点。引导器自身的 text 只给 `P`，rodata 给 `P|NX`，data 给 `P|W|NX`，三段都不带 `PS`，全是 4K 粒度。内核段则按页合并所有覆盖该页的段的权限：任一覆盖段可写就置 `W`，任一可执行就清 `NX`，如果同一页既 W 又 X 直接 `fatal!`。因为段按页对齐后可能共享页，这个合并是必须的，不能逐段各写一次了事。

## 构建页表：build_page_tables

```rust
pub fn build_page_tables(img: &Image, bits: u8) -> u64
```

顶层位移 `top` 在 5 级时是 48，4 级时是 39，也就是顶层索引所在的那一位。返回值是顶层页表的物理地址。它按顺序建四块映射。

恒等映射只遍历类型为 RAM 的内存描述符，逐个描述符做 2M 对齐扩展后映射成 `P|W|NX`。描述符之间即使重叠也无所谓，后写的会覆盖同一个 2M 项。这一步同时记录所有 RAM 的最高物理地址 `max_end`。

帧缓冲单独按 GOP 报告的地址和大小再做一次 2M 恒等映射，因为帧缓冲通常是 MMIO，不在 RAM 描述符里；`max_end` 也会被它抬高。

HHDM 从物理 0 连续映射到 `max_end`，虚拟地址是 `PB_HHDM_BASE + 物理地址`，同样 2M、`P|W|NX`。这里连续映射意味着 RAM 之间的空洞以及 `max_end` 以下的 MMIO 也会被覆盖，这是有意的。映射前会用 `canonical` 检查 HHDM 的首尾，`PB_HHDM_BASE` 为 0 或 `max_end` 为 0 时整块跳过。

引导器自身按 PE 段符号定位：`_start` 固定在 RVA 0x1000，所以加载偏移是 `&_start - 0x1000`，text/rodata/data 的 RVA 和大小都加这个偏移。三段都是 4K 恒等映射，权限如上。text 必须保持可执行，因为切完 CR3 之后还要继续执行 `jump.S` 里的代码。

最后是内核的高半段。先对所有段的首尾做 `canonical` 检查，不通过就 `fatal!`，然后逐页算目标物理地址：`va + (seg.paddr - seg.vaddr)`，每个段用自己的 delta，所以物理布局不必是恒等的。页权限就是前面说的跨段合并结果。

需要注意的是，这里没有单独检查内核的物理地址是否落在已映射的 RAM 范围内，也没有检查内核虚拟地址是否会和 HHDM 重叠。链接脚本和镜像布局得保证这些前提，否则建出来的表看起来正常，跳过去才炸。

## 32 位交接参数：PmParams

```rust
#[repr(C)]
pub struct PmParams {
    pub entry: u32,
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
    pub esi: u32,
    pub edi: u32,
    pub stack_top: u32,
}
```

字段顺序就是 `jump.S` 里的偏移，不能改：

| 偏移 | 字段 | 用途 |
| --- | --- | --- |
| 0 | entry | `ret` 的目标，压栈后弹出 |
| 4 | eax | 通用寄存器初值，multiboot2 放启动 magic |
| 8 | ebx | 通用寄存器初值，multiboot2 放 info 地址 |
| 12 | ecx | 通用寄存器初值 |
| 16 | edx | 通用寄存器初值 |
| 20 | esi | 通用寄存器初值，32 位 Linux 放 boot_params 指针 |
| 24 | edi | 通用寄存器初值，最后加载 |
| 28 | stack_top | 新栈顶 |

所有字段都是 32 位，所有地址都必须落在 4GiB 以下，因为分页关掉之后 CPU 只认物理地址。`Default` 会把没用到的寄存器置 0，32 位 Linux 协议要求的 `ebp=0` 由汇编额外保证。

## 跳进 64 位内核：jump / arch_x86_64_jump

```rust
pub unsafe fn jump(entry: u64, cr3: u64, stack: u64) -> !
```

Rust 侧只是转调 `asm/x86_64/jump.S` 的 `arch_x86_64_jump`，SysV 参数依次在 rdi、rsi、rdx。汇编做的事是：`cli`、写 CR3、加载自带的 64 位 GDT、用远返回把 CS 换成 0x08，把 ds/es/ss 设成 0x10、fs/gs 清零，然后 `rsp = stack`、`rbp = 0`、`jmp *rdi`。GDT 里 0x08 是 64 位代码段，0x10 是数据段。

副作用和坑都集中在“写 CR3 之后”这段时间。从 `mov %rsi, %cr3` 开始，取指、GDT、栈都必须已经在新页表里可访问。引导器 text 的恒等可执行映射保证 `jump.S` 自己还能跑，GDT 在引导器 data 段里也有恒等映射，栈则必须是新页表覆盖的物理内存（调用方传的是 Boot Services 分配的 RAM，落在恒等映射里）。如果换成 HHDM 或高半的栈地址，必须确认那张表里真的有对应映射。

`arch_x86_64_jump` 完全不动 CR4，所以 LA57 状态原样保留，`bits` 必须和硬件当前模式一致。它也不重新设置 fs/gs 的 MSR 基址，只清选择子。跳过去之后中断仍是关的，函数不返回。

## 退回 32 位：arch_enter_32bit

```rust
pub fn arch_enter_32bit(params: *const PmParams) -> !
```

给 multiboot2 和 32 位 Linux 引导路径用：关分页、退长模式、按传统 32 位保护模式把控制权交给内核。`params` 指向栈上的 `PmParams`，在分页关闭后仍要被读到，所以它本身也必须在 4GiB 以下且物理可寻址。

顺序是有讲究的。先 `cli`、`cld`、加载 32 位 GDT，把零 IDT 的运行时地址算进 esi（32 位模式没有 RIP 相对寻址）。然后先在分页仍开启的情况下远返回到 32 位兼容代码段；如果先清 CR0.PG，CPU 会立刻按 32 位解码后面的指令，`push`/`lea` 这些就会被解释错。到了 32 位段之后再依次清 CR0.PG、CR4.PAE、EFER.LME，`lidt` 装一个空 IDT。

最后按偏移填寄存器：eax/ebx/ecx/edx/esi 从 4/8/12/16/20 取，esp 从 28 取，把 entry 压到新栈上，再从 24 取 edi，清 ebp，`ret` 弹出 entry。这样内核入口看到的是 `esp = stack_top`，entry 已经被消费掉。edi 放在 push 之后加载，避免参数指针被提前覆盖。

这段代码执行完就没有中断处理了：IF 为 0，IDT 是空的，任何异常都会直接 triple fault。入口、栈、参数结构、multiboot info 或 boot_params 全都必须是 4GiB 以下的物理地址。

## 硬件随机数

```rust
pub fn rng_init()
pub fn rng_available() -> bool
pub fn random_u64(out: &mut u64) -> i32
```

`rng_init` 读 CPUID 叶子 1，看 ECX 第 30 位（RDRAND），结果存进一个 `SyncCell<bool>`。它在 `arch::init` 里被调用一次，早于任何 KASLR 决策。

`random_u64` 在没探测到 RDRAND 时直接返回 -1。探测到的话最多重试 10 次 `rdrand`，每次用 `setc` 取 CF；某次成功就把值写进 `out` 并返回 0，10 次都失败也返回 -1。失败时 `out` 保持原样，不会被写脏。它不检查返回值是否全零，只看 CF，这是 RDRAND 的正常用法。

上层 native 逻辑在 `random_u64` 失败或 `rng_available()` 为假时关掉 KASLR，没有软件 PRNG 兜底。也就是说这里的失败处理就是“如实报告，调用方降级”。

## 高半基址与停机

```rust
pub fn high_half_base(bits: u8) -> u64
```

5 级返回 `0xFF00_0000_0000_0000`，其余返回 `0xFFFF_8000_0000_0000`。这是 KASLR 选随机基址时的下界，上界固定到 `u64::MAX`，因此要求内核能放在整个高半负地址空间里。

```rust
pub fn halt() -> !
pub fn reboot() -> !
pub fn boot_hartid() -> u64
```

`halt` 是死循环里的 `cli; hlt`，中断被反复关闭。NMI 之类可能把 CPU 从 hlt 里弄出来，但循环会立刻再 hlt 回去。

`reboot` 走 UEFI Runtime Services 的 `ResetSystem(RESET_COLD, ...)`；拿不到 runtime 表就退化成 `halt`，不做 0xCF9 或键盘控制器复位。

`boot_hartid` 在 x86_64 上恒为 0，只是为了让上层代码不用分架构写条件编译。
