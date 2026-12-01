# Multiboot2 引导协议

给现成的 Multiboot2 内核（GRUB 那套约定）用，boot.cfg 里写 `protocol=multiboot2` 或 `mb2`。加载器把 ELF32/ELF64 内核按 `p_paddr` 铺到 4GiB 以下，拼一个 Multiboot2 信息结构，然后退到 32 位保护模式，用 `eax = 0x36d76289`、`ebx = 信息结构地址` 交接。整个实现只在 x86_64 上编译。

## 为什么只有 x86_64

`src/proto/multiboot2.rs` 的实体放在 `#[cfg(target_arch = "x86_64")] mod imp` 里。非 x86_64 平台只保留一个桩：

```rust
pub fn boot(_entry: &crate::config::Entry) -> !
```

它直接 `fatal!("multiboot2 is only supported on x86_64")`。这不是暂时没写，而是协议本身绑死了 x86 的 32 位保护模式入口和 `eax/ebx` 约定，换架构没有对应语义。

## 读内核、校验 ELF

进 `elf_load` 之前先过 `require_signature(path, Kind::Image)`：策略要求验签时，读文件、算 SHA-256、验 PKCS#7，不通过就停机。模块走 `Kind::Module`，所以 `sign-file` 追加过签名的模块可以直接用。`docs/secureboot.md` 有完整规则。

```rust
unsafe fn elf_load(data: *const u8, size: u64) -> Option<Mb2Elf>
```

先 `read_hdr`：文件至少 64 字节，`\x7fELF`，`EI_DATA == 1`（小端），`EI_CLASS` 为 1 或 2。然后要求 `e_type` 是 2（EXEC）或 3（DYN），`e_machine` 是 3（i386）或 62（x86_64），`e_phentsize` 必须恰好是 32 或 56，并且程序头表 `phoff`、`phnum*phentsize` 落在文件内。任一不满足返回 `None`，`boot` 打印 `not a valid multiboot2 ELF kernel` 后停机。

注意它不检查 `PT_INTERP`、不认动态链接，也不做 Multiboot2 头（那 32 字节的 `0xE85250D6` 结构）校验，只当成普通 ELF 装载。

真正用到的头部字段不多：`e_type`（偏移 16）、`e_machine`（18）、`e_entry`（ELF64 在 24，ELF32 在 24 但只有 4 字节）、`e_phoff`（64 位在 32、32 位在 28）、`e_shoff`（64 位 40、32 位 32）、`e_phentsize`（64 位 54、32 位 42）、`e_phnum`（56/44）、`e_shentsize`（58/46）、`e_shnum`（60/48）、`e_shstrndx`（62/50）。32 位文件的所有地址都按 32 位读再零扩展成 u64，所以天然不会超过 4GiB，但段本身仍要过上面那道 `paddr + memsz` 检查。

## 段按 p_paddr 加载，且必须低于 4GiB

遍历程序头，只处理 `p_type == PT_LOAD` 且 `memsz != 0` 的段。先要求 `filesz <= memsz`、文件区间合法、段数不超过 `PB_ELF_MAX_SEGS`（16），否则整体失败——注意是整体失败，不是跳过坏段。

物理地址取 `p_paddr != 0 ? p_paddr : p_vaddr`，两者都为 0 时按 0 处理。然后做两道检查：`paddr + memsz` 不能溢出，且必须 `<= 0xFFFF_FFFF`（代码里的 `FOUR_GIB`，实际是 4GiB-1 这个上界）。越界直接返回 `None`，没有“裁掉尾部”之类的处理。所有段的第一遍只统计 `min_pa/max_pa`（各自按 4KiB 对齐），第二遍才真正拷贝：`alloc_pages_at(min_pa, (max_pa-min_pa)/4096)` 一次占住整段跨度，逐段 `copy filesz`、把 `memsz-filesz` 清零。

入口也要检查：`e_entry < 4GiB`，且落在 `[min_pa, max_pa)` 里，否则失败。`Mb2Elf` 里还会顺手记下节头表的位置和数量；如果 `shnum != 0` 但 `shentsize == 0` 或节头表越界，不是报错，而是把 `shnum` 清 0，后面就不生成 ELF sections tag。

## 模块、initrd 与内存图

`load_modules` 最多装 `PB_MAX_MODULES + 1` 个（16 个显式模块加 1 个 initrd）。先按 `entry.modules` 的顺序加载，最后如果配了 initrd，就把它当成**最后一个模块**追加进去——Multiboot2 没有独立的 initrd 概念，内核只能从 module 列表里认。每个都走 `load_blob_below`：`alloc_pages_below(4GiB, pages)`，页数至少 1，零字节文件也占一页，读入字节数必须等于文件大小。路径用 `pb_strdup` 拷进池内存，再按 NUL 结尾重新借成 `&'static str`（借用期只是方便，实际由池内存持有）。任何模块加载失败 fatal。

内存图这边先 `map_get` 拿一份，按当时的描述符数 `n` 分配 `n * 24` 字节的池数组，`collect_mmap` 逐条转换，跳过 `number_of_pages == 0` 的项。类型映射：Conventional/BootServices code+data→可用(1)，ACPI reclaim→3，ACPI NVS→4，Unusable→5，其余→保留(2)。记录条数后释放原始内存图。

## Buf 为什么要走两遍

信息结构必须在 4GiB 以下、且是一整块连续内存，头部第一个 u32 要写总长度。问题是在真正落笔之前根本不知道总长：cmdline 和每个模块路径的长度、内存图条目数、有没有 framebuffer/ACPI/ELF sections，都会影响大小。UEFI 的页分配又不能“先占一块再原地扩”。

所以先跑一遍 `Buf::count_only()`：`base` 为空指针、`cap` 为 `u64::MAX`，`alloc` 只累加按 8 字节对齐后的偏移，不写任何字节；`alloc_string` 同样只预留 `8 + len`。这一遍拿到 `need.off` 就是 `info_size`，中途 `overflow` 为真则 fatal。然后按 `info_size` 的页数 `alloc_pages_below(4GiB, ...)` 并清零，再把同一个 `Buf` 换成 `base = 实际地址、cap = info_size` 跑第二遍，逐项写 tag。因为两遍走的是同一套 `alloc` 顺序，第二次的偏移和第一次完全一致，不会错位。最后把最开始那 8 字节的头部写成 `total_size = out.off` 和保留字段 0。`total_size` 是 u32，结构本身也就不能超过 4GiB。

核心的分配逻辑就是两条：

```rust
fn alloc(&mut self, size: u64) -> u64        // 8 字节向上取整后前进
fn alloc_string(&mut self, kind: u32, s: &str) -> u64
```

`alloc` 里 `aligned = (size + 7) & !7`，越界就把 `overflow` 置真并返回 0；`alloc_string` 预留 `8 + len`，统计阶段因为 `base` 为空、`ptr()` 返回空指针，所以它在写完偏移后直接返回，不落任何字节，真正写 `kind`、取整后的 `size` 和字符串本体是在第二遍。第二遍用的 `cap` 正好等于第一遍算出的总长，理论上不会再 overflow，一旦发生说明两遍走的分配序列不一致，属于代码 bug。

## 生成哪些 tag

实际顺序是：头部、cmdline（有才写）、bootloader、基本内存、内存图、framebuffer（有才写）、每个模块、ACPI（有才写）、ELF sections（有才写）、end。所有 tag 都按 8 字节对齐。

- 头部：8 字节，前 4 字节是总长，后 4 字节保留为 0。
- cmdline（类型 1）：`entry.cmdline` 非空时写，`8 + len` 再补 NUL。
- bootloader（类型 2）：固定字符串 `Platypux-Boot-RS`。
- 基本内存（类型 4）：16 字节。`mem_lower` 固定 640（KiB），`mem_upper` 是把内存图里所有可用区间从 1MiB 起算、截到 4GiB 后求和再除以 1024 得到的 KiB 数。
- 内存图（类型 6）：16 字节头加每条 24 字节，`entry_size = 24`、`entry_version = 0`。
- framebuffer（类型 8）：GOP 有效才写，`fb_type = 1`（RGB），填地址、pitch、宽高、bpp 和三原色位移/位宽。
- 模块（类型 3）：每条 16 字节加路径字符串，`mod_start/mod_end` 是截断到 u32 的物理地址。
- ACPI（类型 14 或 15）：有 RSDP 才写；系统表 revision `>= 0x00020000` 时拷 36 字节并标成新 ACPI，否则拷 20 字节标老 ACPI。
- ELF sections（类型 9）：有节头表才写，20 字节头加原样拷贝的节头表，`shndx` 是字符串表索引。
- end（类型 0）：8 字节，收尾。

信息结构本身、模块内容和栈都还在内存里，内核接管后可以照常读；但引导器不给任何页表，内核一进来就得自己建映射再打开分页。内存图里标成可用的只有原来 UEFI 的 Conventional 和 BootServices 区间，Loader 区间在这里被算作保留，内核别把加载器占过的页当空闲内存直接覆盖。没有 framebuffer、没有 RSDP、没有节头表时，对应 tag 干脆不出现，内核要按“找不到就用 ACPI 或纯文本”的方式处理，不能假设它们一定在。

## 交接约定与 arch_enter_32bit

```rust
unsafe { crate::arch::x86_64::arch_enter_32bit(&params) }
```

跳转前先 `exit_boot_services()`，再分配 16 页（64KiB）**4GiB 以下**的栈。`PmParams` 的字段顺序必须和 `asm/x86_64/jump.S` 的偏移对上：`entry` 在 0、`eax` 在 4、`ebx` 在 8、`ecx` 12、`edx` 16、`esi` 20、`edi` 24、`stack_top` 28。这里只填 `entry = img.entry as u32`、`eax = 0x36d76289`、`ebx = info_addr as u32`、`stack_top`，其余保持 0，所以 `ecx/edx/esi/edi` 交接时都是 0。

`arch_enter_32bit` 的过程值得记一下，顺序错了就 triple fault：先 `cli; cld`，加载 32 位 GDT，把零 IDT 的运行时地址放进 `esi`。然后**在分页还开着的时候**用远返回切进 32 位兼容代码段——这一步必须在清 `CR0.PG` 之前，因为一旦关分页，CPU 立刻按 32 位解码，后面的 `pushq`/`leaq` 会被错误解释。进了 32 位段后再装数据段选择子，依次清 `CR0.PG`、`CR4.PAE`、`EFER.LME`，`lidt`，从参数结构里取出通用寄存器，把入口压栈、设 `esp`、清 `ebp`，最后 `ret` 跳进去。这样 `ebp` 和 `edi` 满足 Linux/Multiboot 类 32 位入口“应为 0”的约定。

交接那一刻 CPU 的状态是：32 位保护模式、分页关闭、中断关闭（`cli` 之后没有开）、段寄存器全是扁平 4GiB 段、`esp` 指向刚分配的栈顶、`eax` 和 `ebx` 按约定放魔数和信息结构地址。IDT 被换成一个长度为 0 的空表，任何异常都会直接崩，内核要尽早装自己的 IDT。GDT 也是加载器临时那份，内核不能依赖它长期有效。

## 为什么全在 4GiB 以下、也不谈大页

因为这条路径交出去的是 32 位保护模式、分页关闭的 CPU。关掉分页后只有 32 位物理地址可用，信息结构里的指针、模块起止、入口都得塞进 u32；加载器在这条路上根本不建页表，2MiB/1GiB 大页也就无从谈起，任何依赖 64 位虚拟映射的东西在 `CR0.PG` 清零那一刻就没了。所以内核段用 `alloc_pages_at` 固定在低地址，模块、信息结构、栈统一 `alloc_pages_below(4GiB, ...)`。只要有段或模块落到 4GiB 以上，要么分配直接失败，要么地址被截断，都走 fatal，不会“尽量试试”。

## 几个硬上限

```rust
const FOUR_GIB: u64 = 0xFFFF_FFFF;
const MB2_BOOTLOADER_MAGIC: u32 = 0x36d7_6289;
const PB_ELF_MAX_SEGS: usize = 16;
const PB_MAX_MODULES: usize = 16;
```

PT_LOAD 段超过 16 个直接判失败，不会截断。模块槽位一共 17 个（16 个显式模块加 1 个 initrd），装到上限就 `break`，后面的静默丢掉——配置解析本身已经把模块数限制在 16，正常触发不到。信息结构总长必须小于 4GiB，且要能在 4GiB 以下找到足够连续页。`FOUR_GIB` 这个名字有点误导，它是 4GiB-1，所有比较都是“小于等于这个值”。

## 失败行为

内核路径为空、文件读不出、ELF 不合法、任何段越界、模块或 initrd 装不到 4GiB 以下、信息结构超出 u32、栈分配失败，全部 fatal 停机。这里没有任何回退分支，也不会退回菜单。
