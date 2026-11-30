# 原生引导协议（PB ABI v4）

原生协议是内核和加载器之间唯一的接口。内核是 PIE 高半 ELF，入口不接收任何参数；它在镜像里放一段 `.pb_requests`，加载器启动时扫描这段、把每个请求的 `response` 指针改写成加载器准备好的结构，然后跳进内核。这一篇讲请求区的字节布局、每个请求对应什么响应、字段怎么用，以及头文件之间的关系。

## 三段式布局

请求区由三个输入段按顺序拼成，必须是 8 字节对齐：

```c
.pb_requests_start:  uint64_t PB_REQUESTS_START_MAGIC;  // 0x9d6f4a2c17b85e30
.pb_requests:        struct pb_request req1, req2, ...;
.pb_requests_end:    uint64_t PB_REQUESTS_END_MAGIC;    // 0x35c8f01a96d24be7
```

加载器遍历内核的每个 PT_LOAD 段，从 `align8(paddr)` 到 `paddr + memsz` 按 8 字节步长找 START magic；找到后从它后面 8 字节开始解析请求，直到遇到 END magic。在某个段找到 START 后就只解析这一段，不会再去后面的段找。如果所有段里都没有 START，或者中途越界、请求头非法、没遇到 END，整个启动被判为请求区非法，直接停机。换句话说，原生内核必须带请求区，没有“旧格式兼容”。

扫描是按 8 字节粗扫的，段里偶然出现与 START magic 相同的 8 字节会被误认成起点；正常编译器产物不会出现，但不要把请求区塞进带随机数据或字符串常量的段。请求区必须在 PT_LOAD 覆盖范围内，只存在于调试段或未映射段里等于不存在。

## PbRequest 头

```c
struct pb_request {
    uint64_t magic;      // PB_REQUEST_MAGIC = 0xc4e9a1357b20df68
    uint32_t type;       // PB_REQUEST_*
    uint32_t size;       // 整个请求的字节数，含本头，必须是 8 的倍数
    uint64_t revision;   // 当前只支持 0
    void *response;      // 加载器回填，内核初始化为 NULL
};
```

`size` 是解析器往后走的唯一依据，填小了会让下一个请求错位，填大了会越过段尾，两种情况都会让加载器拒绝启动。头本身是 32 字节，`PB_REQUEST_ENTRY_POINT` 的扩展体是 8 字节指针，所以它的 `size` 应为 40。

`magic` 不对、`size < 32`、`size` 不是 8 的倍数、`p + size` 超出段尾，任一条件触发就立即失败，不会跳过这个请求继续找。`revision != 0` 的请求会被按 `size` 跳过，`response` 保持 NULL；未知 `type` 同样跳过。这两个规则是新旧版本共存的基础。

`response` 由加载器在应用完 PIE 重定位之后写入，内核不要预置非空值。它指向加载器池内存里的响应结构，是物理地址；入口时恒等映射还在，内核可以直接解引用。需要长期保存的指针要么一直在恒等映射里，要么加 `hhdm_offset` 转成高半地址。

## 请求类型与响应结构

| type | 值 | 请求体 | 响应结构 | 内容 |
|---|---|---|---|---|
| ENTRY_POINT | 2 | `pb_entry_point_request` | `pb_entry_point_response` | 入口覆盖 |
| MEMMAP | 3 | `pb_request` | `pb_memmap_response` | 物理内存图 |
| HHDM | 4 | `pb_request` | `pb_hhdm_response` | 直接映射偏移 |
| FRAMEBUFFER | 5 | `pb_request` | `pb_framebuffer_response` | 显示信息 |
| RSDP | 6 | `pb_request` | `pb_rsdp_response` | ACPI 根指针 |
| SMBIOS | 7 | `pb_request` | `pb_smbios_response` | SMBIOS 入口 |
| MODULES | 8 | `pb_request` | `pb_modules_response` | 模块数组 |
| INITRD | 9 | `pb_request` | `pb_initrd_response` | 初始内存盘 |
| CMDLINE | 10 | `pb_request` | `pb_cmdline_response` | 内核命令行 |
| DTB | 11 | `pb_request` | `pb_dtb_response` | 设备树数组 |
| BOOT_HARTID | 12 | `pb_request` | `pb_boot_hartid_response` | 启动 hart |
| KERNEL | 13 | `pb_request` | `pb_kernel_response` | 内核物理/入口 |
| EFI | 14 | `pb_request` | `pb_efi_response` | 系统表 |
| KASLR_INFO | 15 | `pb_request` | `pb_kaslr_info_response` | 重定位信息 |
| AP_START | 16 | `pb_ap_start_request` | `pb_ap_start_response` | 启动 AP |

类型 1 没有定义，加载器会当作未知类型跳过。加载器不会给缺失项写占位值：响应结构要么整块清零，要么字段被实际值覆盖，所以零就是没有；内核侧统一判空/判零，不要假设加载器一定填了值。

### ENTRY_POINT

```c
struct pb_entry_point_request { struct pb_request request; void (*entry)(void); };
struct pb_entry_point_response { uint64_t revision; uint64_t entry; };
```

`entry` 为 NULL 表示使用 ELF 的 `e_entry`，否则用指定的高半虚拟地址。加载器会检查这个地址落在某个可执行 PT_LOAD 段（`flags & 1`）的 `[vaddr, vaddr+memsz)` 内，不合法就拒绝启动。通过后它单独分配一个响应结构，写 `revision = 0` 和最终入口，把请求的 `response` 指过去，同时改掉实际跳转地址。只有第一个 ENTRY_POINT 请求生效。

### MEMMAP、HHDM、KERNEL

```c
struct pb_memmap_response { uint64_t count, entry_size; struct pb_memmap_entry *entries; };
struct pb_memmap_entry { uint64_t base, length; uint32_t type, reserved; };
struct pb_hhdm_response { uint64_t offset; };
struct pb_kernel_response { uint64_t kernel_phys, kernel_entry; };
```

内存图是加载器在 `ExitBootServices` 之前取的快照，`entries` 是池内存里的连续数组，`entry_size` 是步长。内核遍历时要用 `entry_size` 而不是 `sizeof(struct pb_memmap_entry)`，虽然当前两者都是 24。`length` 单位是字节。`hhdm.offset` 就是 `PB_HHDM_BASE`：物理 0 映射到的虚拟地址，`phys + offset` 得到高半地址。

`kernel_entry` 是重定位后的高半虚拟入口，`kernel_phys` 是镜像物理基址。KASLR 开启时二者都反映平移后的结果。如果用了 ENTRY_POINT 覆盖，加载器只改实际跳转目标和它自己的响应，`kernel.kernel_entry` 仍记录 ELF 入口，两者会不一致。

### RSDP、SMBIOS、DTB、EFI、BOOT_HARTID

`rsdp`、`smbios` 是物理指针，固件配置表里没有就是 0。`dtb` 是 `{count, const uint64_t *dtbs}`，当前只有 riscv64 且 `boot.cfg` 显式列了 `fdt` 才会填，x86_64 恒为 `count = 0`。`efi.system_table` 是 UEFI 系统表物理地址；退出 Boot Services 后这张表里的 BootServices 部分已经失效，只有 RuntimeServices 还能用。`hartid` 在 x86_64 上恒为 0，riscv64 上来自 RISC-V EFI Boot Protocol 的 `GetBootHartId`，协议不可用时也是 0。

### MODULES、INITRD、CMDLINE

`modules` 是 `{count, modules}`，每个 `pb_module` 有 `address`、`size`、`path`、`cmdline`；`path` 是加载器池内存里的 NUL 结尾字符串，当前实现的 `cmdline` 恒为 NULL。`initrd.phys/size` 只在配置了 initrd 时非零。`cmdline.cmdline` 是 NUL 结尾的池内存字符串，配置为空时是 NULL。

这些指针都指向加载器池内存，在内存图里归为 `PB_MEM_BOOTLOADER`，内核不要把它们当可用内存回收，也不要 `free`。

## 内存类型

```c
enum pb_memory_type {
    PB_MEM_USABLE = 1, PB_MEM_RESERVED = 2,
    PB_MEM_ACPI_RECLAIMABLE = 3, PB_MEM_ACPI_NVS = 4,
    PB_MEM_BAD = 5, PB_MEM_BOOTLOADER = 6,
    PB_MEM_KERNEL_AND_MODULES = 7, PB_MEM_FRAMEBUFFER = 8,
};
```

当前加载器的转换规则是：UEFI 常规内存 → 1，Loader code/data → 6，BootServices code/data → 1（取图时还没退出，退出后确实可用），ACPI reclaim → 3，ACPI NVS → 4，Unusable → 5，其余（包括 MMIO、Runtime Services、Reserved）→ 2。类型 7 和 8 定义了但当前没有任何路径会产出：内核页和模块页走的是 Loader data，所以显示为 6；framebuffer 通常是 MMIO，显示为 2。内核不要假设一定能看到 7/8。

## framebuffer

```c
struct pb_framebuffer {
    uint64_t address; uint32_t width, height, pitch;
    uint16_t bpp; uint8_t memory_model;
    uint8_t red_mask_size, red_mask_shift;
    uint8_t green_mask_size, green_mask_shift;
    uint8_t blue_mask_size, blue_mask_shift, reserved;
};
```

`address` 是物理基址，`pitch` 是每行字节数（不是像素数），`bpp` 当前固定 32。`memory_model` 为 0 表示 RGB（红在低位）、1 表示 BGR、2 表示按位掩码；这三种情况下掩码字段都被填好，所以内核可以统一按 shift/size 解码，不必分支：

```c
uint32_t px = *(volatile uint32_t *)(fb.address + y * fb.pitch + x * 4);
uint8_t r = (px >> fb.red_mask_shift) & ((1u << fb.red_mask_size) - 1);
```

没有 GOP 或 GOP 不可用时整个结构为零，`address == 0` 就当没有显示设备。加载器不会主动设置显示模式，分辨率是固件当前模式。

## KASLR 信息

```c
struct pb_kaslr_info_response {
    uint64_t offset, kernel_base, link_base, kernel_phys, size;
    uint64_t range_start, range_end, enabled;
};
```

`offset = kernel_base - link_base`，就是 KASLR 平移量（bias），也是内核 panic 里通常显示的 “Kernel Offset”；KASLR 关闭时它是 0，`kernel_base` 等于 `link_base`。任何链接期虚拟地址加上 `offset` 就是运行时地址。`kernel_base` 是重定位后的高半虚拟基址，`link_base` 是 ELF 里写的链接基址，`kernel_phys` 是对应物理基址，`size` 是虚拟映像跨度 `vmax - vmin`。

`range_start` / `range_end` 是本次启动加载器实际可选的基址闭区间，按 4KiB 步进，`range_end` 是最后一个可选基址而不是上界外一。`enabled != 0` 才表示真的做了随机化；为 0 时这两个字段可能是 0/0，也可能填了范围但随机数获取失败，判断一律以 `enabled` 为准。

即使 `enabled == 0`，PIE 的 RELATIVE 重定位也一定已经应用（bias 为 0），所以内核不能假设“没开 KASLR 就等于没重定位”。

### AP_START

```c
struct pb_ap_start_request {
    struct pb_request request;
    uint64_t entry, arg, stack_size, flags;
};
struct pb_ap_start_response {
    uint64_t cpus, started, failed, bsp_cpu_index;
};
```

`entry` 是 AP 要跳进去的函数地址，按内核页表解释，填高半虚拟地址即可，不需要额外映射。`arg` 原样传到 AP 的第二个参数。`stack_size` 是每核栈字节数，0 表示默认 16 KiB，非 0 会向上取整到页、上限 1 MiB；栈顶给的是物理地址，x86 上满足 SysV 的 `rsp % 16 == 8`（跳板压了返回地址），细节见 [ap-start.md](ap-start.md)。`flags` 既不使用也不检查，必须填 0。整个请求 64 字节，`size` 要写 64，写小了加载器按格式非法拒绝启动。

`entry == 0` 等同于没请求：加载器照样把 `response` 指过去（内容全零），但不启动任何 AP。重复的 AP_START 只有第一条生效，后面的只回填指针，不改变已有结果。

`cpus` 是枚举到的 AP 数，已经去掉 BSP、按 ID 去重、上限 64。`started` 是真正切到内核页表并跳到 `entry` 的核数，判定点在跳板里那条 `jmp`/`jr` 之前，所以函数体自己崩了也照样算进去。`failed = cpus - started`。`bsp_cpu_index` 是 BSP 的 cpu 序号，当前恒 0——AP 的序号是 `1..=cpus`，所以这个 0 不在 AP 序列里，不能拿去索引 AP 数组。

启动发生在 `ExitBootServices` 之后、BSP 跳进内核之前。内核页表已经建好，AP 能直接访问内核地址空间，但内核自己的 `.bss` 清零、构造函数、`kmain` 都还没跑，所以 `entry` 必须先原地等 BSP 放行再碰全局状态——两架构的机制、寄存器约定和这一条时序约束见 [ap-start.md](ap-start.md)。

## 旧加载器与兼容

旧加载器不认识某个 `type` 时不会碰这个请求，`response` 保持内核写入的 NULL；内核必须对每个 response 判空，不能因为编译时放了请求就认为一定有值。请求的 `revision` 大于 0 时，当前加载器按 `size` 跳过，同样留下 NULL——这是给请求结构演进留的余地：加载器遇到不认识的版本会整条跳过，而不是按未知布局硬解，内核拿到 NULL 后自己降级。

如果内核完全没有请求区，当前加载器会拒绝启动，而不是退回旧的参数传递方式。`PB_BOOT_ABI_VERSION`（当前 4）只是头文件里的编译期常量，请求头里没有版本字段，加载器也不检查它；真正的兼容粒度是每个请求的 `revision`。`PB_FLAG_*` 这组宏在当前实现里没有任何使用者。

## 头文件关系

`include/pb.h` 和 `include/pb.rs` 是同一份 ABI 的 C 与 Rust 表达：常量值、结构体字段顺序、指针宽度必须一一对应。`src/pb.rs` 只有一行 `include!`，把 `include/pb.rs` 原样编进 crate；Rust 侧改 ABI 只需要动 `include/pb.rs`，但 `pb.h` 必须同步改，两边不能各写一份。

Rust 侧多了一个 `NativeResponses`，它把十四个响应结构按字段顺序打包，方便加载器一次性分配；它不在 `pb.h` 里，也不属于线上 ABI，内核看不到也不该依赖它的布局。`PB_HHDM_BASE` 在 `pb.rs` 里按 `target_arch` 分别定义，只覆盖 x86_64 和 riscv64。

内核编译时 `Kernel/include/boot.h` 直接 `#include <pb.h>`，头文件搜索路径由 `Kernel/Makefile` 的 `PB_INCLUDE` 决定：默认 `BOOTLOADER=../Bootloader`，所以用的是 `../Bootloader/include/pb.h`；把 `BOOTLOADER` 指到 `../Bootloader-RS` 时则用 Rust 树里的 `include/pb.h`。这两个文件是副本关系，任何字段、常量、枚举的改动都必须同步，否则内核和加载器会在“看起来能编译”的情况下按不同布局解析。

## 内核侧最小用法

请求通常放在 `.data`。加载器是在建页表之前按物理地址改写的，所以放在只读段也能被改到，但没必要依赖这一点；真正不能放的是 `.bss`，内核入口清 BSS 会把加载器写好的 `response` 抹掉。链接脚本还要保证三个段都在 PT_LOAD 内并被 `KEEP`。

```c
__attribute__((section(".pb_requests_start"), used))
static const uint64_t pb_requests_start = PB_REQUESTS_START_MAGIC;

__attribute__((section(".pb_requests"), used, aligned(8)))
static struct pb_request hhdm_request = {
    .magic = PB_REQUEST_MAGIC, .type = PB_REQUEST_HHDM,
    .size = sizeof(struct pb_request), .revision = 0, .response = 0,
};

__attribute__((section(".pb_requests_end"), used))
static const uint64_t pb_requests_end = PB_REQUESTS_END_MAGIC;

void boot_init(void)
{
    struct pb_hhdm_response *h = hhdm_request.response;
    if (h)
        hhdm_offset = h->offset;
    /* 其余请求同样先判空再解引用 */
}
```

链接脚本要把三个输入段按顺序 `KEEP` 进同一个可写输出段，`KEEP` 不能省，否则 `--gc-sections` 会把没有任何符号引用的请求区回收：

```ld
.data : {
    . = ALIGN(8);
    KEEP(*(.pb_requests_start))
    KEEP(*(.pb_requests))
    KEEP(*(.pb_requests_end))
    *(.data .data.*)
}
```

入口依旧没有参数；内核从 `_start` 开始执行后，先保证 BSS 已清零，再读这些已被加载器改写的 `response` 指针。请求区本身不需要内核做任何注册或遍历，布局和 `KEEP` 正确，加载器就会找到它。
