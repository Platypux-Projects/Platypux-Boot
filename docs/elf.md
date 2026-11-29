# ELF 加载（elf.rs）

这是一个只够用的 ELF64 加载器：读程序头、把 `PT_LOAD` 段拷进物理页、找出入口，再按需应用 PIE 的 RELATIVE 重定位。它不解析符号表，不处理动态链接，也不建立页表——页表由 `arch` 下的代码根据 `Image` 里的段信息另外构建。

现在真正接进引导流程的是 `native` 协议：`native::boot` 调 `load_file_high` 装内核，算完 KASLR 偏移后调 `relocate_pie`。`load_low` 目前没有调用者，保留给「按固定物理地址放置低半镜像」的场景。`native` 的模块走的是 `proto::load_blob` 的裸 blob 路径，由内核自己解析，不经过这里。

## 文件头校验

```rust
unsafe fn read_ehdr(data: &[u8]) -> Option<Ehdr>
```

所有加载函数的第一步。检查文件至少有一个 `Ehdr` 大小、`\x7fELF` 魔数、`EI_CLASS == 2`（64 位）、`EI_DATA == 1`（小端）、`e_machine` 与目标架构一致（x86_64 为 62，riscv64 为 243）、`e_type` 是 `ET_EXEC` 或 `ET_DYN`、`e_phentsize` 等于 56、以及程序头表整体落在文件长度内。任何一项不满足都返回 `None`。

`e_version`、`e_ehsize`、节头表都不看。`data` 来自 `fs::load_alloc` 的池内存，不保证按任何边界对齐，所以读取一律用 `read_unaligned`。程序头的读取由 `phdr` 完成，它假定 `read_ehdr` 已经验证过表在文件范围内。

## Seg

```rust
pub struct Seg {
    pub vaddr: u64,
    pub paddr: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub flags: u32,
}
```

字段直接来自程序头，语义随加载方式略有不同：

| 字段 | 来源 | 说明 |
| --- | --- | --- |
| `vaddr` | `p_vaddr` | 链接时的虚拟地址；`relocate_pie` 会整体加 bias |
| `paddr` | `p_paddr` 或分配结果 | `load_low` 用 `p_paddr`，为 0 时退回 `p_vaddr`；`load_high` 自己算 |
| `filesz` | `p_filesz` | 从文件复制的字节数 |
| `memsz` | `p_memsz` | 段占用的虚拟大小，多出来的部分清零 |
| `flags` | `p_flags` | 原样保存，bit0 可执行、bit1 可写、bit2 可读 |

`p_align` 被忽略。同一个 `Image` 里不同段的 `paddr`、`vaddr` 之间没有重叠检查，重叠由 ELF 生成器保证；页表构建阶段会按页合并重叠段的权限。

```rust
impl Seg {
    pub fn page_range(&self) -> (u64, u64)
}
```

返回段覆盖的页对齐虚拟区间 `[start, end)`：`vaddr` 向下取整到 4 KiB，`vaddr + memsz` 向上取整到 4 KiB。它只用于虚拟地址，和 `paddr` 无关。页表构建时对每个段调它，逐页决定映射范围和权限；向上取整意味着最后一个不完整的页也会被映射，段尾之后同一页里的内容在内核看来仍可访问，这是页粒度映射的固有结果。`memsz` 为 0 的段在加载阶段已经被过滤掉，所以这里不会出现空区间。

## Image

```rust
pub struct Image {
    pub entry: u64,
    pub entry_phys: u64,
    pub phys_base: u64,
    pub vmin: u64,
    pub vmax: u64,
    pub rela_vaddr: u64,
    pub rela_size: u64,
    pub count: usize,
    pub segs: [Seg; PB_ELF_MAX_SEGS],
}
```

`entry` 是 `e_entry`，即链接时的虚拟入口；`relocate_pie` 之后变成最终虚拟地址。`entry_phys` 是按「入口落在哪个段的虚拟区间内」换算出的物理地址：`seg.paddr + (entry - seg.vaddr)`。入口不在任何 `PT_LOAD` 段里时加载直接失败。

`load_high` 还会填 `phys_base`（整块物理内存的起始页）、`vmin`/`vmax`（段覆盖的、页对齐后的虚拟范围）以及从 `PT_DYNAMIC` 里读到的 `.rela.dyn` 位置和大小。`load_low` 只填 `entry`、`entry_phys`、`count` 和段表，其余保持 0；因此 `load_low` 的产物不能交给 `relocate_pie`，它没有 `vmin` 和 `phys_base` 可供换算。

`segs` 是固定 16 项的数组，`count` 表示有效项。`Image` 可以整体拷贝，没有堆分配。

## load_low

```rust
pub fn load_low(data: &[u8]) -> Option<Image>
```

按每个 `PT_LOAD` 的 `p_paddr`（为 0 时用 `p_vaddr`）放到固定物理地址，适合链接地址就是物理地址的低半镜像。先扫一遍段表，算出所有段覆盖的最小、最大物理页，用 `memory::alloc_pages_at` 一次性占住整段连续物理内存（段之间的空洞也会被占），然后第二遍逐段复制 `filesz` 字节并清零 `memsz - filesz` 的尾部。

失败条件：头校验不过；`p_filesz > p_memsz`；文件偏移和长度越界；有效段超过 16 个；`paddr + memsz` 溢出；一个段都没有；固定地址分配失败（通常是被固件或其他镜像占了）；入口不在任何段内。它不校验 `p_vaddr` 与 `p_paddr` 的关系，也不做重定位——`ET_DYN` 也能进来，但加载后仍是链接地址。

## load_high

```rust
pub fn load_high(data: &[u8]) -> Option<Image>
```

高半 PIE 的加载路径。只接受 `ET_DYN`，并且每个 `PT_LOAD` 的 `p_vaddr` 最高位必须为 1，否则视为「不是 64 位高半内核」直接失败。`p_paddr` 完全忽略，物理位置由加载器决定。

先收集段并计算页对齐的 `vmin`/`vmax`，要求 `vmax > vmin` 且跨度不超过 1 GiB（`1 << 30`），`vmax + 0xFFF` 不能溢出。然后用 `memory::alloc_pages` 分配 `(vmax - vmin) / 4096` 页连续内存，每段的 `paddr = base + (vaddr - vmin)`，再按这个偏移复制文件内容、清零 BSS。段之间的空洞同样占着物理页，不会被别人复用。

接着遍历 `PT_DYNAMIC`，取 `DT_RELA`、`DT_RELASZ`、`DT_RELAENT`，遇到 `DT_NULL` 停止。`DT_RELAENT` 不是 24 就失败；`rela_size` 必须是 24 的倍数；`.rela.dyn` 必须整体落在 `[vmin, vmax]` 内。没有 `PT_DYNAMIC` 或 `rela_size == 0` 时 `rela_vaddr`/`rela_size` 保持 0，`relocate_pie` 会跳过重定位只做地址平移。

最后用和 `load_low` 相同的办法在段里找入口，换算 `entry_phys`。找不到入口、没有有效段、分配失败、任一 `PT_LOAD` 的虚拟地址不在高半，都会返回 `None`。

有一点容易忽略：`vmin` 按页对齐，但段的 `vaddr` 不一定页对齐，所以 `base + (vaddr - vmin)` 可能落在页中间；文件复制本身没问题，建页表时用的是整页映射和统一的 `paddr - vaddr` 差值，也成立。

## load_file_high

```rust
pub fn load_file_high(path: &str) -> Option<Image>
```

`fs::load_alloc(path)` 读文件后直接调 `load_high`。文件内容在函数返回时释放：所有 `PT_LOAD` 已经复制进新分配的物理页，`PT_DYNAMIC` 也只是读了一遍，不保留文件缓冲。路径读不到、读到的长度不对、或者 `load_high` 失败，都返回 `None`。

目前它只被 `native::boot` 用来加载 `entry.kernel`。模块在 `native` 里是按不透明 blob 装载的（`load_blob`），不经过 ELF 解析；如果以后有需要引导器铺段、重定位的高半 ELF 模块，可以直接复用它，但每个模块都会独立分配一块物理内存，不会和内核对齐。

## relocate_pie

```rust
pub fn relocate_pie(img: &mut Image, bias: u64) -> bool
```

`bias` 是「实际虚拟基址减去链接基址」，即 `new_base - img.vmin`。KASLR 关闭时传 0，但函数仍然必须调用：PIE 里的 `R_*_RELATIVE` 重定位在 bias 为 0 时也要把 `r_addend` 写进槽位。

算法分两步。第一步处理 `.rela.dyn`：重定位表在物理内存里的位置是 `phys_base + (rela_vaddr - vmin)`，这里用的是链接时的 `rela_vaddr`，不受 bias 影响——镜像仍按链接地址铺在 `phys_base` 起的连续页里，此刻还没有任何虚拟地址被平移。逐项读出 `Rela`，取 `r_info` 的低 32 位作为类型；类型 0（`R_NONE`）跳过；不是 `RELATIVE`（x86_64 为 8，riscv64 为 3）就返回 `false`，不支持符号重定位。然后检查 `r_offset` 落在 `[vmin, vmax)` 内且后面至少有 8 字节，否则失败。目标槽位的物理地址是 `phys_base + (r_offset - vmin)`，写入 `r_addend + bias`（`wrapping_add`）。

第二步把所有段的 `vaddr`、`entry`、`vmin`、`vmax` 都加上 bias。`paddr`、`entry_phys`、`phys_base` 不动，它们本来就是物理地址；`rela_vaddr`/`rela_size` 也不动，重定位已经应用完，后续没有人再用它们。

前提是每个重定位目标最终落在可写段里。加载器并不检查 `p_flags`，也不检查槽位是否跨段边界，只检查是否在镜像的虚拟范围内。PIE 链接器通常把需要重定位的槽位放在 `.data`/`.got` 这类可写段，加载阶段页表还没建立，写物理内存不会 fault；等 `arch` 按段权限建好页表后，这些页仍然可写，语义才对得上。如果链接布局把槽位放进了只读或可执行段，加载时不会报错，运行期才会出问题。

这个函数不是幂等的：调用一次后 `vmin` 已经平移，再用同样的 bias 调一次会重复加值，并且重定位表地址也会算错。每个 `Image` 只调一次，且必须在建页表和跳转之前。

## 段权限与 PB_ELF_MAX_SEGS

段权限只保存原始 `p_flags`，解释发生在建页表时。x86_64 和 riscv64 的构建代码都按 `page_range` 逐页扫描：只要有任何覆盖该页的段带 bit1 就置可写，带 bit0 就置可执行；两者同时成立会直接 `fatal!`（W^X）。可读位不参与判断，所有映射页默认可读：x86_64 在不可执行时加 NX 位，RISC-V 则是不加 X 位。

`PB_ELF_MAX_SEGS = 16` 是硬上限。两个加载函数在发现第 17 个有效 `PT_LOAD` 时返回 `None`，不会截断，也不会只加载前 16 个。普通内核和 PIE 模块的段数远小于这个值；如果链接脚本把每个节都单独分成段，先检查这里。

## 调用顺序

内核（native 协议）的典型顺序：

```rust
let mut img = elf::load_file_high(kernel_path).ok_or("load failed")?;
// 根据 img.vmin / img.vmax / 物理内存情况算 KASLR 基址
let bias = chosen_base.wrapping_sub(img.vmin); // 不启用时 0
if !elf::relocate_pie(&mut img, bias) {
    return Err("relocation failed");
}
// 之后 process_requests 用 img.segs 的 paddr/vaddr 找请求区，
// arch::build_page_tables 用 page_range 和 flags 建页表，最后跳 img.entry
```

如果是独立装载的模块，流程是 `load_file_high` 后立刻 `relocate_pie(&mut img, 0)`（不参与 KASLR 时），再把 `img.phys_base`、`entry` 和段信息交给需要的一方。不要对 `load_low` 的结果调 `relocate_pie`，那份 `Image` 缺 `vmin`、`vmax` 和 `phys_base`。
