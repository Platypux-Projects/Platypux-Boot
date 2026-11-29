# riscv64 架构层

`src/arch/riscv64.rs` 管三块：按硬件能力选 Sv39/Sv48/Sv57 并建页表、探测 Zkr 随机源、按原生或 Linux 两种约定跳进内核。native 协议会调 `select_bits`、`build_page_tables` 和 `jump`，Linux 路径用 `jump_linux` 和 `boot_hartid`，Zkr 探测则在 `arch::init` 里由 `src/lib.rs` 触发。`src/arch/mod.rs` 只是转发门面，没有额外逻辑。

这里的 `bits` 是虚拟地址位宽，`satp` 的 MODE 取值是 8/9/10，两者别混。页表页来自 UEFI `AllocatePages`，不释放，所以 `build_page_tables` 必须在 `exit_boot_services()` 之前调用。

## 页表模式选择

```rust
pub fn select_bits(requested: u8, img: &Image) -> u8
```

`requested` 非 0 时按用户指定来：先 `rv_supported`，再 `rv_fits`，任一失败都 `fatal!`，不会偷偷退到更低的模式。`requested` 为 0 时按 57、48、39 的顺序自动挑，先看内核放不放得下（`rv_fits`），再看硬件支不支持（`rv_supported`），取第一个都满足的；三个都不行就 `fatal!`。

`rv_fits` 检查每个段的首尾和入口地址在该位宽下是否 canonical。它不管物理地址，也不管段之间是否重叠。选择依据里没有“物理地址宽度”这一项：代码不查询 PA 位宽，PTE 的 PPN 固定按 44 位处理。真正决定模式的是内核虚拟地址能否在该位宽下 canonical，以及硬件是否接受对应的 satp MODE。

`rv_supported` 会完整建一张该位宽的恒等映射表，把 `satp` 写成 `(mode << 60) | (root >> 12)`，读回来确认 MODE 位确实是预期值，然后把原来的 `satp` 写回去。读回校验是必要的：不支持的模式写入可能被硬件直接忽略，不读回来就会误以为切成功了。

探测期间会短暂切换 `satp`，所以这张表里必须把引导器自己的 text 映射成可执行，`rv_build_identity` 里的 `rv_map_loader` 就是干这个的。原来的 `satp` 必须恢复，因为固件的代码和数据只在自己的页表里有效；`rv_write_satp` 前后都带 `sfence.vma`。

有两个代价需要知道。每探测一个位宽就建一整张恒等映射，页表页不回收，自动模式下最多浪费三张。另一个是 `rv_supported` 只验证 MODE 能写进去，不代表这张表真的能跑，真正的映射错误要到 `build_page_tables` 或跳转后才暴露。

## 页表项与权限位

Sv39、Sv48、Sv57 分别是 3 级、4 级、5 级页表。叶子可以落在 level 0、1、2，对应 4KiB、2MiB、1GiB 三种页大小。PTE 的 PPN 在 bit 10..53，权限在低 10 位：`V`(0)、`R`(1)、`W`(2)、`X`(3)、`A`(6)、`D`(7)。代码只生成 4K 和 2M 两种叶子，虽然 Sv39 以上都支持 1G 页，但 `rv_map2m` 的循环停在 21 位，永远不会在 level 2 写 1G 叶子。中间层只写 `V`，R/W/X 全 0 表示“指向下一级表”。

代码里所有叶子都显式置 `A|D`。有些实现不会自动更新这两个位（Svade），不置就会在第一次访问时缺页；引导器没有缺页处理，所以必须在建表时写好。没有置 `U` 和 `G`，全部是 S 态、非全局映射。

RISC-V 没有 NX 位，不可执行就是不给 `X`。`R=0, W=1` 是保留编码，代码不会产生它：数据页总是 `R|W`，只读页是 `R`，代码页是 `R|X`。内核段的权限按页合并所有覆盖段，任一可写就加 `W`，任一可执行就加 `X`，同页既 W 又 X 直接 `fatal!`。

`rv_split` 用于把已有的 2M 叶子拆成 4K，保留原叶子的低 10 位权限，父项改成只带 `V` 的表指针。它默认被拆的一定是 2M 叶子；因为本文件从不建 1G 叶子，这个前提成立。如果以后加了 1G 映射，这里得一起改。

## 建表：build_page_tables

```rust
pub fn build_page_tables(img: &Image, bits: u8) -> u64
```

返回根页表物理地址，不是 `satp` 值。调用方自己拼 `(mode << 60) | (root >> 12)`，ASID 为 0。顶层位移是 `bits - 9`：Sv39 是 30，Sv48 是 39，Sv57 是 48。

恒等映射从物理 0 开始一直铺到最高物理地址，全部 2M、`V|R|W|A|D`。最高地址取所有内存描述符（不管类型）和帧缓冲的上界，再截到 `1 << (bits - 1)`，也就是只映射当前模式能寻址的低半区间。之所以不管描述符类型连续铺，是因为 UEFI 内存图通常不列设备 MMIO，中间的空洞也得能访问。

HHDM 是第二块，虚拟地址 `PB_HHDM_BASE + 物理地址`，同样 2M、`V|R|W|A|D`，范围 0 到同一个最高物理地址。映射前检查首尾在该位宽下 canonical，`PB_HHDM_BASE` 为 0 或最高地址为 0 时跳过。

引导器自身是第三块，按 PE 段的 RVA 加加载偏移定位，全部 4K 恒等映射：text 是 `V|R|X|A|D`，rodata 是 `V|R|A|D`，data 是 `V|W|A|D`。text 必须可执行，理由和 x86 一样：写 `satp` 之后还要继续执行后面的指令，也还要执行 `sfence.vma`。

最后是高半内核段，逐页 4K 映射，基准权限 `V|R|A|D`，按段属性加 `W` 或 `X`，目标物理地址是 `va + (seg.paddr - seg.vaddr)`，每个段用自己的 delta。它和恒等映射可能落在同一张表里：如果内核链接在低半，`rv_map4k` 会通过 `rv_split` 把已经存在的 2M 叶子拆开，不会直接覆盖。

这里同样没有检查内核物理地址是否落在实际 RAM 内，只保证虚拟地址 canonical。物理布局错了要等内核访问时才炸。

## 高半基址

```rust
pub fn high_half_base(bits: u8) -> u64
```

Sv39 返回 `0xFFFF_FFC0_0000_0000`，Sv48 返回 `0xFFFF_8000_0000_0000`，Sv57 返回 `0xFF00_0000_0000_0000`。这三个值分别是第 38、47、56 位以上全 1 的 canonical 高半起点，KASLR 从这里开始往 `u64::MAX` 选随机基址。自动选择倾向最高位宽，所以同一份内核在不同固件上可能拿到不同的 `high_half_base`，KASLR 的范围也跟着变。

## 原生跳转：jump

```rust
pub unsafe fn jump(entry: u64, hartid: u64, stack: u64, satp: u64) -> !
```

汇编顺序是：`csrci sstatus, 2` 清 SIE，`csrw sie, zero` 关所有中断源，写 `satp`，`sfence.vma zero, zero` 刷新 TLB，`sp = stack`，最后 `jr a0`。约定是 a0 放入口、a1 放 hartid，`satp` 和 `stack` 由编译器分配普通寄存器传进来。

`jr a0` 说明 a0 必须一路活到跳转，中间不能再被覆盖；a1 只作为参数约定，内核入口是否使用由内核自己决定。这份实现没有给 a2 赋值，跳转时 a2 里是编译器留下的任意值，内核不能把它当第三个参数用。写 `satp` 和 `jr` 之间只改了 sp，没有访存，但取指本身要经过新页表：入口所在的页必须在新表里可执行，`sp` 指向的栈也必须在新表里有映射。native 路径的内核栈来自 Boot Services 分配的 RAM，落在恒等映射范围内，所以能直接用。

函数不返回，SIE 保持关闭，`sie` 也保持全 0。跳过去之后内核要自己重新配置中断。这里动的是 `sstatus` 而不是 `mstatus`：引导器运行在 S 态，`mstatus` 归 M 态固件管，S 态只能通过 `sstatus.SIE` 关中断。

## Linux 跳转：jump_linux

```rust
pub unsafe fn jump_linux(entry: u64, hartid: u64, dtb: u64, stack: u64) -> !
```

和 `jump` 的差别只有三点：`satp` 写成 0，也就是完全关掉 MMU；a1 不是 hartid 而是 DTB 物理地址，hartid 放 a0；入口地址先放进 t0，最后 `jr t0`。清 SIE 和清 `sie` 的动作一样。

关 MMU 意味着跳转后所有地址都是物理地址，`entry`、`dtb`、`stack` 以及内核接下来访问的一切都得是物理地址，并且能被平地址访问。Linux 路径也没有建页表，`build_page_tables` 只服务原生协议。这里的寄存器布局对应 RISC-V Linux 的启动约定：a0 = hartid，a1 = dtb。

## Zkr 探测：rng_init

```rust
pub fn rng_init()
```

探测分两条信息来源。固件 ISA 字符串决定“要不要试”，CSR 实测决定“到底能不能用”。

FDT 路径：先校验 magic `0xD00D_FEED`，从头部取 `off_struct`(偏移 8)、`off_strings`(12)、`size_struct`(36)，顺序扫描 structure block。遇到 `FDT_BEGIN_NODE` 跳过节点名（含结尾 0 并按 4 字节对齐），遇到 `FDT_PROP` 读长度和名字偏移，只处理名字正好是 `riscv,isa` 的属性，再在属性值里按 `_` 分隔找 `zkr` 令牌。匹配区分大小写，而且是整 token 相等，所以 `zkr1p0` 这种带版本后缀的写法不会被认出来。扫描不限于 CPU 节点，任何节点上的 `riscv,isa` 都算。

ACPI 路径：从 RSDP 找 RHCT。RSDP 版本大于等于 2 时优先读偏移 24 的 XSDT 物理地址，为零再退回偏移 16 的 RSDT；逐个表项比对签名，表长度小于 36 直接放弃。RHCT 里 `node_count` 在偏移 48、`node_offset` 在 52，节点头是 2 字节 kind、2 字节 length。kind 为 0 的是 ISA 字符串节点，字符串长度在节点偏移 6，内容在偏移 8，代码会把长度截到 `length - 8` 防止越界。没找到 RHCT 返回 -1，找到但没 zkr 返回 0，找到 zkr 返回 1，这个三态决定了 `isa_known` 要不要置位。

决策顺序是：有 DTB 就认为 ISA 信息已知；FDT 里找到 zkr 就跳过 ACPI。否则有 RSDP 就查 RHCT，只要返回非负也认为信息已知。最终如果 ISA 说支持 zkr，必须再用 CSR 实测一次，实测失败就禁用，不迷信固件声明；如果 ISA 明确没有 zkr，直接放弃，不再 probe；只有拿不到任何 ISA 信息（没有 DTB，且 RSDP/RHCT 也查不到）时，才单独依赖 CSR probe。

这里有个容易忽略的点：`isa_known` 看的是“有没有 DTB/RHCT”，不是“有没有找到 riscv,isa”。如果 DTB 存在但没写这个属性，代码会认为固件已经表态“不支持”，从而跳过 CSR 探测，可能漏掉实际可用的 Zkr。

## seed CSR probe

Zkr 的 seed CSR 是 0x015，规范要求用读-写指令访问。`csrr` 实际是 `csrrs rd, csr, x0`，属于只读访问，即使 CSR 存在也会触发非法指令，所以 `read_seed` 用的是 `csrrw {}, 0x015, zero`。

CSR 不存在或当前模式无权访问时，这条指令会 trap。引导器此时还跑在固件的 trap 环境里，不能让它落到固件处理程序，所以 `probe_seed_csr` 临时把 `stvec` 指向 `asm/riscv64/start.S` 里的 `riscv_zkr_probe_trap`。这个 trampoline 把 `sepc` 加 4 跳过出错的 `csrrw`，把 `zkr_trap_flag` 置 1，然后 `sret`。

`stvec` 的低两位是 MODE，Direct 模式要求为 0。如果处理函数地址只按 2 字节对齐，写进去的值低两位可能是 `10`（保留模式），QEMU 一类实现会直接忽略这次写入，非法指令仍然交给固件，固件在 S 态下就崩了。所以汇编里显式 `.balign 4`。这也是为什么不能随手把处理函数写成普通 Rust 函数。

探测过程会保存并恢复 `sstatus` 和 `stvec`，期间清掉 SIE。写完 `stvec` 后会读回校验，不相等就说明写入没生效，直接恢复并返回 false，绝不带着不确定的 trap 环境去执行 `csrrw`。读 seed 的结果被丢弃，probe 只验证“能不能访问”，不验证熵是否就绪。

还有一个实现上的坑：trampoline 会改写 t0、t1、t2，但 Rust 侧的 `asm!` 没有声明这三个 clobber。正常路径上编译器不一定在这三个寄存器里放活跃值，但严格说这是个隐患，改这段代码时别在 `read_seed` 前后依赖 t0-t2 的活性。

## 随机数读取

```rust
pub fn random_u64(out: &mut u64) -> i32
```

没探测到 Zkr 直接返回 -1。探测到的话读四轮，每轮拿 16 位拼进结果，最后得到 64 位。每轮最多试 16 次，看 seed 返回值的高两位 OPST：0 是 BIST、1 是 WAIT、2 是 ES16（可用）、3 是 DEAD。遇到 ES16 就取低 16 位，遇到 DEAD 立即返回 -1，16 次都没等到 ES16 也返回 -1。循环里没有延时，纯靠重试次数等熵源。

失败时 `out` 不被改写。上层拿到 -1 就关 KASLR，和 x86 的行为一致，没有软件 PRNG 兜底。

## 停机、复位与 hartid

```rust
pub fn halt() -> !
pub fn reboot() -> !
pub fn boot_hartid() -> u64
```

`halt` 先 `csrci sstatus, 2` 清 SIE，再在循环里 `wfi`。SIE 关掉后即使有 pending 中断也不会进 handler，wfi 被唤醒后循环继续，效果就是停住。

`reboot` 和 x86 一样走 Runtime Services 的 `ResetSystem(RESET_COLD, ...)`，拿不到 runtime 就 `halt`。

`boot_hartid` 在 Boot Services 还活着时调用。它用 `RISCV_BOOT_GUID` 去 `locate_protocol`，拿 `RiscvEfiBootProtocol`，再调 `get_boot_hart_id` 取当前启动 hart 的 ID。协议找不到、返回空指针、或者两个 EFI 调用任一失败，都返回 0。注意 0 本身也是合法 hartid，所以调用方没法区分“真的 hart 0”和“查询失败”，这是接口的固有限制。
