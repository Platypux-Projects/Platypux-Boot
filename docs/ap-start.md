# AP 启动

`PB_REQUEST_AP_START` 让内核把 BSP 之外的核拉起来，跳到内核指定的函数。这件事只能由加载器做：`ExitBootServices` 之前只有它能调固件分配页、读 ACPI 表、用 BootServices 的时间服务；之后内核还没开始执行，没有任何代码能发 INIT/SIPI 或做 SBI 调用。所以请求在 native 协议里解析，实际启动塞在建完页表、退出 BootServices 的那一小段窗口里。

请求与响应的字段定义在 [pb.md](pb.md) 的 AP_START 一节，这里讲实现。

## 两个阶段

启动拆成两步，分界点是 `ExitBootServices`。

`prepare` 在退出之前跑，代码在 `src/arch/x86_64_smp.rs` 和 `src/arch/riscv64_smp.rs`。它做的都是需要固件的事：从 RSDP 找 MADT 或 RHCT、枚举 AP、给每核分配栈、把跳板拷到目标物理页、把跳板页映射进内核页表、用 `Stall(1000)` 标定 TSC（x86）。任何一步失败就打印一行原因、把核数清 0 然后返回，`boot` 照常跳进内核，只是响应里三个计数全是 0。

`start` 在退出之后跑。它只做三件事：往跳板数据页写参数、发启动信号、轮询计数。这期间不能碰任何固件服务，所以 `start` 里没有 `kprint`，也没有错误分支——起不来的核只体现为 `failed` 加一。

关中断这件事比看起来重要。`ExitBootServices` 一返回，固件的 IDT 和中断处理程序就全作废了，但 UEFI 只保证把 8254 关掉，LAPIC 定时器或者别处仍然 armed 的设备照样会打中断，一路跳进已经不存在的处理程序，返回地址是垃圾，接着就是 `#PF` 叠 `#DF`。所以 `memory::exit_boot_services()` 在调固件之前就先 `cli`（riscv 是清 `sstatus.SIE`），调用失败再恢复原状重试；`start` 里也再关一次做兜底。这个坑只有真机时序才会踩到——QEMU 上偶尔能复现，表现是卡在 `SMP: N AP(s) prepared` 之后一动不动，`-d int` 里能看到 `Servicing hardware INT=0x20`。

`entry == 0` 时两个阶段都不进，`response` 保持全零。

## x86_64

AP 列表来自 MADT 的 Local APIC 结构（type 0）和 x2APIC 结构（type 9），只取 `flags & 1` 置位的项，按 APIC ID 去重，再删掉 BSP 自己的 ID。BSP 的 ID 在 x2APIC 模式下从 `IA32_X2APIC_APICID`（MSR 0x802）读，否则从 MMIO `0xFEE00020` 的高 8 位读。枚举上限 64 个，多出来的直接丢弃。

跳板在 `asm/x86_64/ap_trampoline.S`，固定放在物理 0x8000，参数页在 0x9000。SIPI 只带一个 1 字节向量，AP 从实模式 `vector << 12` 开始执行，所以这个地址没法自由选。跳板分三段：16 位实模式设段寄存器和临时栈、装 GDT、开 CR0.PE；32 位设数据段、从 0x9000 取回 CR4 和 CR3、置 EFER 的 LME 与 NXE、开 CR0.PG；64 位设栈、取参数、记账、跳到 `entry`。跳板里所有地址都写成 `0x8000 + 偏移` 的绝对形式，因为链接期地址和运行期物理地址对不上。

64 位段在跳之前先 `pushq` 一个返回地址（跳板自己的停机循环），再 `jmp *entry`。这是为了凑出 SysV 的 `rsp % 16 == 8`——编译器假设函数是被 `call` 进来的、栈上已经压了返回地址。少了这一下，`entry` 里只要出现 `movaps`、按值传结构体或者 `-mavx` 生成的代码，第一条指令就 `#GP`。压了之后入口可以直接是 C 函数，它要是真返回，就落到 `cli; hlt` 的死循环里，不会跑飞。

参数页按 8 字节一项：

| 偏移 | 内容 |
|---|---|
| 0x00 | CR4 |
| 0x08 | CR3 |
| 0x10 | 栈顶 |
| 0x18 | cpu 序号 |
| 0x20 | arg |
| 0x28 | 已上线计数 |
| 0x30 | entry |
| 0x38 | CR0 |

CR4 和 CR3 从 BSP 复制，AP 进长模式时用的页表和内核完全一致，`entry` 因此可以是普通的高半地址。CR4 里带着 PAE 和可能的 LA57，EFER 的 NXE 也一起打开，保证 AP 和 BSP 的寻址状态没有差别。

CR0 也照抄 BSP。INIT 之后 CR0 是 0x60000010，CD 和 NW 都是置位的，如果只在 AP 自己的 CR0 上 or 一位 PG，AP 会带着关缓存的 CR0 进内核——性能是一方面，更麻烦的是内核里读 CR0 会看到一处和 BSP 不一样的位。

启动是逐核串行的：写参数、发 INIT、等 10 ms、发 SIPI、等 200 µs、计数还没涨就再补一个 SIPI、然后轮询计数最多 1 s。INIT 和 SIPI 都是写 ICR，x2APIC 模式写 MSR 0x830（目的核在它的高 32 位，一次写完），xAPIC 模式写 MMIO 0x310 再写 0x300，写完都等 ICR 的 delivery status 位清零再往下走。第二次 SIPI 是防丢包的兜底，只在核还没报到时候才发——SIPI 会把目标核的 CS:IP 复位到实模式，对着一个已经切到长模式的核再发一次不是补发，而是把它打回去。

超时用 TSC 算，`cycles_per_ms` 由 `Stall(1000)` 前后两次 `rdtsc` 得出。拿不到 BootServices 时它是 0，这时所有延时函数直接返回，等待退化成固定圈数的忙等（5000 万次左右），等不到就记 `failed` 继续下一个核，不会把整机卡死在这里。

0x8000 和 0x9000 是硬编码的，因为 SIPI 向量只有一个字节、跳板里所有地址又都是绝对形式。`prepare` 用 `AllocateAddress` 把这两页要下来，之后再写，所以它们在内核拿到的内存图里是 `PB_MEM_BOOTLOADER`，不会被当成空闲内存；分配失败就打印原因、放弃启动 AP，不会硬写别人家的内存。真正危险的只剩一种情况：固件把这两页留着但允许分配，同时自己还在用——按 UEFI 的约定这不该发生。

LAPIC 页要单独映射。x86 的页表只对 `is_ram_type` 为真的区间做恒等映射，MMIO 不在其中，而 `start` 在退出 BootServices 之后还要写 ICR。`prepare` 用 `map_identity_4k` 把 `lapic & !0xFFF` 映射成 P|W|NX 再加 PCD|PWT——不带这两位的话这页就是可缓存的 WB，QEMU 不模拟缓存看不出来，真机上写进 ICR 的 IPI 可能一直留在 cache 里。

映射只是准备，还得能用上：`start` 一进来就 `mov cr3` 切到这张表。退出 BootServices 之后 BSP 仍跑在固件那张表上，那里面 LAPIC 的属性是什么、有没有映射，加载器都不知道；切过来之后 BSP 和 AP 才算是同一套映射。切 CR3 不会踩自己的栈——加载器的代码、数据、交接栈在 `build_page_tables` 里都映射过。

跳板页同样单独映射成 4 KiB，只有 present 位，可执行且不可写。这几处会拆掉原有的 2 MiB 大页。拆的时候低 12 位里除了 PS 之外全部搬到 4 KiB 表项上，只有 PAT 要换位：2 MiB 页的 PAT 在 bit 12，4 KiB 页的 PAT 在 bit 7，照搬过去会让整页物理地址偏移 4 KiB。

拆完之后，指向页表的那个 PD 项**不能**带 NX。x86 的 NX 是逐级生效的，PD 项设了 NX，下面 4 KiB 表项写成可执行也没用。这个错误的表现很有迷惑性：加载器切完 CR3 之后，执行自己 `.text` 的下一条指令就缺页，而 CR2 和 RIP 都指向一个看着完全正常的低半地址。所以 NX 只下放到每个 4 KiB 表项，PD 项只保留 P/W/PWT/PCD（PAT 也不行，bit 12 在这一级是物理地址位）。

## riscv64

AP 列表有两条来源。ACPI 那条来自 RHCT：节点 `kind` 为 0xFFFF 的是 RINTC，`hart_id` 在节点偏移 8；其余 kind（0 是 ISAC、1 是 HDENV、2 是 HTIM）跳过。没有 RHCT 的板子走设备树：沿 FDT 结构块走一遍，收 `/cpus/cpu@N` 的 `reg`。两条路的结果按 hart id 去重后合并——带 ACPI 的机器往往两边都有一份，合并不会重复计数。hart id 再删掉 `boot_hartid()` 返回的那个。

DTB 只认 `/cpus` 下名字是 `cpu` 或 `cpu@...` 的节点，读 `reg` 的第一个 32 位单元当 hart id。这是 `reg = <0x0>` 这种单 cell 写法；多 cell 的 `<0x0 0x1>` 只取第一格，对 hart id 编号靠前的平台是对的，再往后就得改成解析 `#address-cells`。

跳板页和数据页都是 `alloc_pages(1)` 现分配的，不像 x86 那样钉在低地址——riscv 上固件对低地址的占用没有统一约定，硬编码的风险更大。跳板页被 `map_identity_4k` 映射成 `V|R|X|A|D`，数据页映射成 `V|R|W|A|D`。数据页本来就会被 RAM 的大页恒等映射顺带盖住，但跳板切完 satp 之后还要往计数槽里写一次，那一刻用的已经是内核的表，显式映射一遍就不必依赖那个巧合。

启动走 SBI HSM 的 `sbi_hart_start(hartid, start_pa, opaque)`，EID 0x48534D、FID 0。第三个参数会原样出现在新 hart 的 `a1` 里，跳板就靠它找到数据页。跳板只做这些事：把 `a1` 存进 `s0`、从数据页读 satp 和栈顶、读 entry 和 cpu 序号、读 arg、写 satp、`sfence.vma`、`amoadd.d` 记一个数、`jr` 到 entry。除了最后那次跳转，所有加载都相对 `s0`，所以跳板页放在哪个物理地址都行。

数据页的布局：

| 偏移 | 内容 |
|---|---|
| 0 | satp |
| 8 | 栈顶 |
| 16 | cpu 序号 |
| 24 | entry |
| 32 | arg |
| 40 | 计数指针 |
| 48 | 计数槽 |

偏移 40 存的是指向 48 的指针，看着多余，但 `amoadd.d zero, t3, (t2)` 需要一个寄存器里的地址，`s0+40` 这种形式只能当源操作数。指针和槽分开也让改布局时只动一处。

等待上限是一秒，按 timebase 换算成 tick 数。timebase 优先取设备树的 `/cpus/timebase-frequency`（挂在根节点上的 `/timebase-frequency` 也认），没有就取 RHCT 表头 offset 40 的 `time_base_freq`——那是 36 字节 ACPI 头加 4 字节 reserved 之后的 u64，全系统一个值，和 DTB 的对应属性等价。两条都没有才退回 10 MHz，也就是 QEMU virt 的配置。

不能把 10^7 写死。10 MHz 的机器上它是一秒，1 GHz timebase 上只有 10 ms，慢一点的 SBI 实现会被误记成 `failed`。SBI 返回非 0 时不等待，直接记 `failed`，这点比 x86 好——`hart_start` 会明确告诉你 hart 不存在或已经在跑。

`ecall` 的 `a1` 必须按“输入兼输出”声明。SBI 只把错误码放 `a0`，但沿用了 SBI 的返回约定，`a1` 会被写回一个值（成功时通常是 0）。把它当成纯输入的唯一依据是“我没有读它”，编译器会认为寄存器里的 `start` 在调用后仍然有效，于是下一轮循环直接把残留的 0 传进去——AP 会从地址 0 开始取指，表现是只有第一个核能起来，其余两个在 `epc=0` 上取指故障。

## 寄存器与栈约定

| | x86_64 | riscv64 |
|---|---|---|
| 第一个参数 | `rdi` = cpu 序号 | `a0` = hartid |
| 第二个参数 | `rsi` = arg | `a1` = cpu 序号 |
| 第三个参数 | — | `a2` = arg |
| 栈指针 | `rsp` = 栈顶 | `sp` = 栈顶 |
| 其他 | `rbp = 0`，方向标志已清 | — |

riscv 多给一个 `a0` 是因为 hartid 和内核眼里的序号不一定相同，可以跳号，也可以不从 1 开始，写 per-cpu 数组时用 `a1` 更省事。x86 的 hartid 恒为 0，没有信息量，就只传了 cpu 序号。

cpu 序号从 1 开始，BSP 算 0。响应里的 `bsp_cpu_index` 就是 BSP 的 cpu 序号，恒 0，和 AP 序列里的 0 号不冲突——AP 根本没有 0 号。这个名字是有意改过的：字段如果叫 `bsp_index`，很容易被读成“BSP 在 AP 数组里的下标”，然后写出 `percpu[bsp_index]` 撞到第一个 AP 上。内核按 `MAX_APS` 准备 per-cpu 数组的话，下标上限是 64。

栈默认 16 KiB，`stack_size` 非 0 时向上取整到页，上限 1 MiB（再大的值按 1 MiB 算，避免 `stack_size + 0xFFF` 溢出成 0 页）。每核一份，由加载器 `alloc_pages` 分配，位置任意，内核不能假设它和内核栈相邻。

`rsp`/`sp` 拿到的是**物理地址**，不是内核虚拟地址。这是刻意的：加载器建的页表里 RAM 是恒等映射的，`arch_x86_64_jump` 交给 BSP 的栈也是物理地址，两者一致；`entry` 跑起来时页表还是加载器交出去的那张，物理地址就是有效地址。同理，内核如果打算在别处重建页表，得先把这段恒等映射保留下来，或者一进 `entry` 就换到自己的栈上再往下走。

x86 的 `rsp` 满足 SysV 的函数入口约定：`rsp % 16 == 8`，也就是“`call` 刚压完返回地址”的状态。跳板自己压了一个返回地址来凑这个对齐，所以 `entry` 可以直接是 C 函数，不用再套一层汇编桩——SSE 的 `movaps`、按值传结构体、`-mavx` 都不会在这里翻车。riscv 只要求 16 字节对齐，没有这个偏移。

这些栈页在内存图里归为 `PB_MEM_BOOTLOADER`，启动之后不能当空闲内存回收。这一点靠的是 `build_memmap()` 的调用位置：它必须排在页表、AP 栈、跳板页都分配完之后，否则快照里这些页还是 Conventional，内核的 buddy 会把 AP 正在用的栈发出去。native 协议里这个调用被放在 `smp_prepare` 之后、`ExitBootServices` 之前，multiboot2 的 mmap 和 linux 的 e820 同理。

还有一层：`build_memmap()` 返回的那个 `PbMemmapEntry` 数组本身就是快照之后才分配的，在快照里它自己也挂在 Conventional 上。内核拿到这张表，第一件事就是把承载表的页当空闲页收走。所以填完之后要从表里把覆盖这个数组的那一段挖出来，降级成 `PB_MEM_BOOTLOADER`——必要时把一条描述符拆成“前段 + bootloader + 后段”三条。数组按 `count + 8` 申请，拆两条也放得下；实在放不下就整条降级，宁可少报一点可用内存。

AP 不应该从 `entry` 返回。x86 上返回会落进跳板的停机循环，riscv 上是 `jr` 之后的一条无效指令，两边都不能指望。

## AP 比 BSP 早进内核

这是最容易踩的一条：`start` 在 BSP 跳转之前就把 AP 全拉起来了。也就是说 AP 执行 `entry` 的时候，内核的 `.bss` 还没清、构造函数没跑、`kmain` 一行都没执行。AP 那边看到的是一份“刚被加载器拷进去、除此之外什么都没发生”的内存。

所以 `entry` 的第一件事必须是原地等 BSP 放行，不能直接去碰任何全局状态：

```c
static volatile u64 ap_ready;   /* .bss，加载器已经把页清零 */

void ap_entry(u64 cpu, u64 arg)
{
    while (!ap_ready)
        ;
    /* 到这里 BSP 已经初始化完，可以读全局变量了 */
    ap_main(cpu, arg);
}

void kmain(void)
{
    /* 清 bss、初始化内存管理、建立 per-cpu…… */
    ap_ready = 1;
}
```

放行标志本身也有个前提：它所在的页必须在 `entry` 跑到之前就是可读写、且内容已清零的。加载器只会 `PT_LOAD` 段里 `memsz > filesz` 的部分清零，`.bss` 正好落在这个范围；手写链接脚本把 `.bss` 排除在 `PT_LOAD` 之外的话，这个标志会带着垃圾值，AP 可能一进去就直接冲过去。

逐核串行启动还带来另一层乱序：第 N 个核上线时，第 N-1 个可能已经在等放行了。入口要能处理“同时有好几个核在自旋”，别指望它们按编号来。

## 计数与失败

`started` 在跳板记账之后、跳进 `entry` 之前统计：x86 是 `lock incq 0x9028` 之后立刻 `jmp`，riscv 是 `amoadd.d` 之后立刻 `jr`。所以它只说明 AP 成功切到内核页表并准备执行 `entry`，不说明 `entry` 跑了什么。入口里第一条指令就缺页的话，`started` 照样算它。

`failed` 的含义比较实。x86 上是 1 秒内计数没涨，通常是 AP 没收到 SIPI、卡在实模式、或者 CR3 传错；riscv 上是 SBI 明确报错，或者 1 秒内没记账。两种情况这些核都不会再上线，内核只能当它们不存在。

`cpus` 只是枚举结果，和能不能起来无关。MADT、RHCT 或设备树里列了但物理上不存在的核，会稳定地进 `failed`。

## 限制

`entry` 不做任何校验。不在可执行段、没有映射、地址写错，都只会在 AP 上触发一次缺页或非法指令，表现为 `started` 涨了但系统里少一个核。加载器不像 ENTRY_POINT 那样检查它是否落在某个 PT_LOAD 段内——AP 入口本来就常常是内核里的普通函数，但这也意味着写错不会有任何提示。

`flags` 不检查，填非 0 不报错也没有效果。将来加位定义时可以靠它做兼容。

只能在 native 协议下用。multiboot2 和 linux 协议没有请求区，也就没有这个能力。

BSP 不进 `entry`。请求只启动 AP，内核自己从 `_start` 开始，入口函数要在核数对不上时能自己判断。

## 测试

`tests/ap/` 是一个最小载荷，两架构共用一份源码。freestanding C，x86 走 COM1，riscv 走 UART MMIO，除链接脚本里的三段请求区和一个 `pb_ap_start_request` 外不依赖任何东西。

```bash
make -C tests/ap all
```

产出 `tests/ap/build-x86/ap-test.elf` 和 `tests/ap/build-rv/ap-test.elf`，配合同目录的 `boot.cfg` 装进 FAT 镜像当 `/boot/platypux-kernel.elf`，用 `-smp 4` 起 QEMU。

载荷自己也演示了“等 BSP 放行”：`ap_entry` 先在一个 `.bss` 标志上自旋，BSP 打完 `cpus=... started=...` 才把它置 1；之后三个 AP 按 cpu 序号轮流打印，`AP cpu=1/2/3` 三行是整齐的。串口没有锁，这个轮流打印只是为了让输出好读，不代表加载器或内核提供了任何顺序保证。判据是 `started == cpus`。

riscv 上 BSP 的 hart id 每次可能不同（EFI 不保证从 0 号开始），所以 `AP cpu=1 hart=N` 里的 N 每次都不一样，cpu=1 也不一定是 hart 1。要核对某个核，看同一行里 cpu 和 hart 的对应关系，别跨次比较。
