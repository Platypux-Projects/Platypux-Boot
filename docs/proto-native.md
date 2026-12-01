# 原生引导协议（native）

这是 Platypux 内核自己的引导协议，给高半（higher-half）PIE ELF64 内核用。boot.cfg 里 `protocol=native` 或者干脆不写 protocol 时走这条路。加载器负责把内核放到物理页、按 KASLR 平移虚拟地址、应用 RELATIVE 重定位，再把一组 response 指针 patch 进内核的 `.pb_requests` 请求区，最后建页表跳进去。

## boot_main 的分发顺序

入口在 `src/proto/mod.rs`：

```rust
pub fn boot_main()
```

它先调 `config::load()`。配置文件依次尝试 `/boot/boot.cfg`、`/boot.cfg`、`/EFI/BOOT/boot.cfg`，都读不到或者解析后 `entry_count == 0` 就返回 `None`。`boot_main` 这里只是打印一行提示然后返回，不算致命错误，上层 `efi_main` 会落到 `arch::halt()`。读到配置后打印条目数、默认项、超时，再调 `menu::menu_select(cfg)` 拿到 `idx`。

选中条目后清屏，打印标题、协议名、内核路径，然后按 `entry.protocol` 分发：`PB_PROTO_MULTIBOOT2`（1）走 `multiboot2::boot`，`PB_PROTO_LINUX`（2）走 `linux::boot`，其余（包括 0/native 和未知值）都走 `native::boot`。注意未知协议值会静默回落到 native，而不是报错。

## native::boot 的完整流程

```rust
pub fn boot(entry: &Entry) -> !
```

`entry.kernel` 为空直接 `fatal!`。之后每一步的失败基本都是 fatal，没有回退，唯一的“降级”是 KASLR 关闭。流程按顺序是：

第零步，`require_signature` 先过一遍验签闸门（`Kind::Image`）：`verify=off` 时直接放行，否则把文件读进池内存算哈希、查信任表，不通过就 `fatal!`，一个字节都不会被解析。initrd、DTB 用同样的闸门，模块用 `Kind::Module`（多认一种尾部追加签名）。细节见 `docs/secureboot.md`。

第一步，`elf::load_file_high(path)` 把内核读进来。`load_high` 只接受 ELF64 小端、`e_type == ET_DYN`（PIE）、机器码 62/243，且每个 PT_LOAD 段的 `p_vaddr >> 63 != 0`（必须是高半）。物理地址会被完全忽略：加载器算出 `vmin/vmax`（页对齐，跨度上限 1GiB），一次性 `alloc_pages` 出连续物理页，把每段的 `paddr` 定为 `base + (vaddr - vmin)`，拷 `filesz`，把 `memsz-filesz` 清零。同时从 `PT_DYNAMIC` 里读 `.rela.dyn` 的地址与大小。入口必须落在某个段内，否则失败。任何一步失败都会让这里返回 `None`，`boot` 打 `cannot load high-half ELF kernel` 后停机。

第二步，如果配了 initrd，用 `load_blob` 加载；失败 fatal。`load_blob` 先用 `fs::size` 拿大小，零字节文件直接返回 `(0, 0)`，否则按 `(size+4095)/4096` 分配页并读入，读到的字节数必须等于文件大小，否则返回 `None`。

第三步，加载模块。`nmod = entry.module_count`，先 `alloc_pool(nmod * sizeof(PbModule))` 分配模块表并清零，再逐个 `load_blob`，填 `address`、`size`、`path = pb_strdup(path)`，`cmdline` 置空。任何模块加载失败都是 fatal，不会跳过。

第四步，分配 `NativeResponses`（池内存，先写 `Default`），然后 `alloc_stack(64 * 1024)` 分配内核栈。

第五步，填 response。`hhdm.offset = PB_HHDM_BASE`；`kernel.kernel_phys = img.phys_base`、`kernel_entry = img.entry`；`hartid = arch::boot_hartid()`；`efi.system_table = st()`；cmdline 非空就 `pb_strdup`；initrd 非零才填 `phys/size`；有模块才填表和数量；GOP 有效时 `fill_fb`；RSDP、SMBIOS 从固件表取。只有 riscv64 会处理 fdt 列表：`fdt_count > 0` 时分配 `u64` 数组，逐个 `load_blob` 并把物理地址填进去。

第六步，`select_bits` 选分页位宽（x86_64 看 CR4.LA57，riscv64 还要结合镜像地址），然后做 KASLR：算出平移量、应用 RELATIVE 重定位、填 `kaslr` 响应。

第七步，建页表（x86_64 得 CR3，riscv64 得根表再拼 `satp`）。请求了 AP_START 的话，`smp_prepare` 紧接着在这张表上分配每核栈、留出跳板页并映射进去。

第八步，`build_memmap()` 取内存图快照，转成 `PbMemmapEntry` 数组并写 `entry_size`。这一步必须排在页表和 AP 相关分配之后：那些页都是 `EfiLoaderData`，早一步取快照的话它们在里面还是 Conventional，内核会把正在用的页当空闲内存发出去。之后 `ExitBootServices`、`smp_start`（拉起 AP 并回填 `ap_start`），最后跳进内核。

## pb_strdup 与栈分配

```rust
pub fn pb_strdup(s: &str) -> *const u8
```

按 `len + 1` 分配池内存，拷字符串再补 NUL；分配失败返回空指针。它用的是 `memory::alloc_pool`，也就是 UEFI `AllocatePool` 的 `EFI_LOADER_DATA` 池，不是页分配。native 里 cmdline 和模块路径都走它，且不检查返回值——真失败了 response 里就是空指针。

```rust
pub fn alloc_stack(bytes: u64) -> u64
```

页数按 `(bytes+4095)/4096` 向上取整，用 `alloc_pages` 任意地址分配，返回 `addr + pages*4096` 作为栈顶。所以栈顶是页对齐的（自然也是 16 字节对齐），native 固定传 64KiB。分配失败直接 fatal。

## KASLR 选地址

是否启用看 `entry.kaslr`：`PB_KASLR_OFF` 一律不开；`PB_KASLR_ON` 强制尝试；`AUTO` 则看 `arch::rng_available()`。开了但硬件没有随机源（x86 的 RDRAND、riscv 的 Zkr seed CSR）会打印一行然后关掉，不报错。

可用区间以 `arch::high_half_base(bits)` 为起点，跨度取镜像大小 `image_size = img.vmax - img.vmin`。槽位数 `slots = (u64::MAX - hb + 1 - span) / 4096`，非零时把 `range_start/range_end` 记为 `[hb, hb + (slots-1)*4096]`。`random_u64` 成功后 `base = hb + (r % slots) * 4096`，`bias = base - img.vmin`（按 u64 回绕），标记 `kaslr_applied`。这一步只改虚拟地址，物理页不动。

不管 KASLR 开没开，`elf::relocate_pie(&mut img, bias)` 都必须执行（关闭时 `bias = 0`）。它遍历 `.rela.dyn`，只接受 `RELATIVE` 重定位（类型 0 跳过，其它类型返回 false），把每个槽写成 `r_addend + bias`，然后把所有段的 `vaddr`、`entry`、`vmin/vmax` 一起加上 bias。失败 fatal。

重定位后要把 `resp.kernel.kernel_entry` 更新成新的 `img.entry`，再填 `resp.kaslr` 的八个字段：`offset`（即 bias）、`kernel_base`（平移后的 vmin）、`link_base`（平移前的 vmin）、`kernel_phys`、`size`、`range_start`、`range_end`、`enabled`。

## process_requests 与 ENTRY_POINT 覆盖

```rust
fn process_requests(img: &mut Image, resp: &mut NativeResponses) -> bool
```

它在**重定位之后**扫描每个段：从 `align8(seg.paddr)` 到 `seg.paddr + memsz`，按 8 字节步长找 `PB_REQUESTS_START_MAGIC`。某个段里第一个命中的位置就当作请求区起点，找不到就换下一个段。整张图都找不到起点时，函数在末尾返回 `false`，`boot` 因此 fatal（`invalid native request area`）——也就是说原生内核必须带请求区。

从起点+8 开始解析请求：先看是不是 `PB_REQUESTS_END_MAGIC`，是就返回成功。否则要求请求头完整、`magic == PB_REQUEST_MAGIC`、`size >= sizeof(PbRequest)`、`size` 是 8 的倍数、且不越过段尾，任一不满足立即返回 `false`，不会跳到下一个段重试。`revision != 0` 的请求直接按 `size` 跳过。已知 kind 会把 `response` 指向 `NativeResponses` 里对应的字段，未知 kind 跳过。

`PB_REQUEST_ENTRY_POINT` 单独处理：请求体是 `PbEntryPointRequest`，`entry` 为空表示用 ELF 的 `e_entry`，否则用请求指定的地址。指定地址必须落在某个**可执行**段（`flags & 1 != 0`）的 `[vaddr, vaddr+memsz)` 内，否则打印并返回 `false`。通过后分配一个池内存的 `PbEntryPointResponse`，写 `revision = 0` 和 `entry`，把请求的 `response` 指过去，同时把 `img.entry` 改成选中值。只有第一个 ENTRY_POINT 请求生效，后面的直接跳过。这个覆盖发生在重定位之后，所以校验的是平移后的地址；内核启动时拿到的入口就是这个值。

## 请求区的布局约束

请求区是一串 8 字节对齐的结构。开头是 8 字节的 `PB_REQUESTS_START_MAGIC`，结尾是 8 字节的 `PB_REQUESTS_END_MAGIC`，中间每个请求都以 `PbRequest` 打头（`magic`、`kind`、`size`、`revision`、`response` 五个字段），后面可以跟各自的扩展体。`size` 算的是整个请求（含扩展体）的长度，必须是 8 的倍数；解析器完全靠它往后走，所以填错就会让后续请求错位然后 fatal。`response` 由加载器回填，内核不要预置。因为扫描会把整个段按 8 字节粗扫一遍找起点，段里其它地方偶然出现与 START magic 相同的 8 字节会误判，正常不会发生，但写内核链接脚本时别把请求区放在带随机数据的段里。

## 内存映射与页表

```rust
pub fn build_memmap() -> Option<(*mut PbMemmapEntry, u64)>
```

取一份内存图，按描述符数加 8 项分配池数组，逐条转换：常规内存→usable(1)，Loader code/data→bootloader(6)，BootServices code/data→usable(1)，ACPI reclaim→3，ACPI NVS→4，Unusable→bad(5)，其余→reserved(2)。`length` 是 `pages*4096`。转完释放内存图缓冲区。

多要的 8 项是给最后一步用的：数组本身是快照**之后**才分配的，在快照里它还挂在 Conventional 上，原样交给内核等于让内核把承载内存图的那页当空闲页收走。所以填完之后要把覆盖这个数组的那一段挖出来改成 bootloader——必要时把一条描述符拆成“前段 + bootloader + 后段”。容量不够就整条降级，宁可少报几个字节的可用内存。

它按的是调用那一刻的内存图，所以调用点就是“哪些页算加载器的”这条分界线：页表、AP 栈、跳板页这些在它之后分配的，在内核眼里仍然是 Conventional。`boot` 里它排在 `build_page_tables` 和 `smp_prepare` 后面、`ExitBootServices` 前面，中间只夹着一次重取内存图的 `ExitBootServices` 重试。

```rust
pub fn fill_fb(fb: &mut PbFramebuffer)
```

先把整个结构体清零，再在 GOP 有效时填入 `address/width/height/pitch/bpp`、`memory_model` 以及三原色的掩码位宽和位移。GOP 无效时保持全零，内核看到一个 `address == 0` 的 framebuffer 就当没有显示设备。response 结构本身在分配后写成全零，所以“没填”和“不可用”是同一种表现，内核侧统一按零值判断。

`NativeResponses` 里各字段的语义就是“指针非空/数值非零才算有效”：`memmap.count == 0` 表示没图，`modules.count == 0` 表示没模块，`initrd.size == 0` 表示没 initrd。加载器不会为缺失项写占位值。

x86_64 的页表构建里只有 `is_ram_type` 为真的区间才做恒等映射：Loader、BootServices、Runtime services、Conventional、ACPI reclaim/NVS、Persistent memory 都算 RAM；Unusable 和 MMIO 不算（帧缓冲另外单独映射）。riscv64 则不看类型，从 0 连续映射到最高物理地址（UEFI 内存图本身不含设备 MMIO），再单独把内核段按高半地址映射。x86_64 走 `build_page_tables` 得 CR3，riscv64 得根表并拼出 `satp = (mode << 60) | (root >> 12)`。两边都对内核段做严格 W^X 检查，同一页同时被可写段和可执行段覆盖会 fatal。

最后 `exit_boot_services()`，再跳转。x86_64 是 `arch::x86_64::jump(entry, cr3, stack_top)`，保持长模式换 CR3 后 `jmp`；riscv64 是 `arch::riscv64::jump(entry, hartid, stack_top, satp)`，先写 satp、刷 TLB、设 sp，再 `jr a0`，a0/a1 分别放入口和 hartid。退出 BootServices 之后不能再调用任何固件服务，所以所有分配和字符串拷贝都必须在这之前完成。

## 哪些失败是致命的

native 这条路上几乎没有可恢复错误。内核 ELF 不合法、initrd/模块/设备树读失败、请求区缺失或格式错、重定位失败、页表构建失败、栈分配失败，全部走 `fatal!` 打印后停机，不会回到菜单重选。能继续的只有两处：KASLR 没有随机源或没有可用槽位时打印一行然后继续（`bias = 0`），以及 `pb_strdup` 返回空指针时把空指针写进 response。配置本身读不到属于更上层的行为——`boot_main` 直接返回而不是 fatal。
