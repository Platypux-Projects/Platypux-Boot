# Linux 引导协议

给原版 Linux 内核用，boot.cfg 里写 `protocol=linux`。同一条入口按架构分两套实现：x86_64 处理 bzImage，走 32 位保护模式的 boot protocol；riscv64 处理 Image，按 2MiB 对齐装载、重建 FDT，然后以 MMU 关闭的状态跳进去。

## x86_64：bzImage 的 32 位引导协议

```rust
pub fn boot(entry: &Entry) -> !
```

读文件之前先过 `require_signature`（`Kind::Image`）：验签不通过就停机，bzImage 的头一个字节都不会被解释。initrd 和 FDT 走同一道闸门，规则见 `docs/secureboot.md`。

先把整个文件读进内存，然后做一串硬性校验，全部不通过即 fatal：`fsize >= 0x206`，`0x202` 处的 4 字节等于 `"HdrS"`（`0x53726448`）；`0x1F1` 的 `setup_sects` 为 0 时按 4 处理，`rm_size = (setup_sects + 1) * 512` 必须小于文件长度；`0x206` 的协议版本不低于 `0x202`；`0x211` 的 `loadflags` 必须置了 `LOADED_HIGH`（bit0）；`0x1FE` 的 boot flag 必须是 `0xAA55`。任何一项不符都说明不是可引导的 bzImage。

### boot_params 零页

`boot_params` 优先放在 `0x90000`，`alloc_pages_at(0x90000, 1)` 失败就退到 `alloc_pages_below(0x9F000, 1)` 任意低地址，两者都失败才 fatal。拿到后整页清零，再把 setup header 从文件 `0x1F1` 拷到零页同一偏移，结束偏移是 `0x202 + 文件[0x201]`（`0x201` 是 setup 开头那条跳转指令的长度），上限截到 `0x290`，且必须大于 `0x1F1`。

### 定位保护区内核

`rm_size` 之后的部分是保护模式内核，`data_size = fsize - rm_size`。协议版本 `>= 0x20A` 时读 `0x260` 的 `init_size`，实际预留 `alloc_size = max(data_size, init_size)`。是否可重定位看版本 `>= 0x205` 且 `0x234` 非零；可重定位时对齐取 `0x230` 的 `kernel_align`（为 0 则不覆盖默认 4KiB），并读 `0x258` 的 `pref_address`（`>= 1MiB` 才采用）。默认首址 1MiB，向上按对齐取整。

分配是个循环：地址加 `alloc_size` 超过 4GiB 直接 fatal；`alloc_pages_at(addr, pages)` 成功就停；失败时不可重定位就 fatal，可重定位就 `addr += align` 重试。选中后把 `rm_size` 起的内容整段拷过去。

### 回填 setup header

拷好内核后，把 `0x214` 的 `code32_start` 写成目标物理地址（32 位入口）；`0x210` 的 `type_of_loader` 写 `0xFF`；`loadflags` 置上 `CAN_USE_HEAP`（0x80）、清掉 `QUIET`（0x20）；`0x224` 的 `heap_end_ptr` 写 `0x8E00`；`0x1FE` 的 boot flag 清 0（表示已由加载器处理）；`0x1FA` 的 `vid_mode` 写 `0xFFFF`（普通模式）；`0x1E0` 的 `alt_mem_k` 写 `32 * 1024`。

cmdline 非空时按 `len + 1` 分配**4GiB 以下**的页，拷 NUL 结尾字符串，把地址写进 `0x228` 的 `cmd_line_ptr`。initrd 非空时先 `fs::size`，协议版本 `>= 0x202` 时读 `0x22C` 的 `initrd_addr_max`（为 0 视为 4GiB），按该上限 `alloc_pages_below`，读入后校验字节数，再把地址和大小写进 `0x218` 的 `ramdisk_image`、`0x21C` 的 `ramdisk_size`。RSDP 如果有，写到 `0x070`（8 字节）。

### e820 表

```rust
fn build_e820(bp: *mut u8)
```

取一份内存图，跳过 `number_of_pages == 0` 的项，最多写 128 条（`0x2D0` 起，每条 24 字节：8 字节基址、8 字节长度、4 字节类型）。类型映射是 Conventional/BootServices→1（可用），ACPI reclaim→3，ACPI NVS→4，Unusable→5，其余→2（保留）。条数写到 `0x1E8`（一个字节），所以超过 255 条也不会溢出，实际最多 128。写完释放内存图。

### screen_info

```rust
fn fill_efi_framebuffer(bp: *mut u8)
```

GOP 无效就整段不动（保持零，表示没有线性帧缓冲）。有效时填 `0x0F` 的 `video_type = 0x70`（EFI），`0x12/0x14/0x16` 的宽高和 bpp，`0x18` 的 `lfb_base` 取地址低 32 位，`0x1C` 的 `lfb_size`，`0x24` 的 `linelength`。地址超过 32 位时把高 32 位写 `0x3A` 的 `ext_lfb_base`，并在 `0x36` 的 `capabilities` 置 `0x02`（64 位基址有效）。三原色的 size/pos 按偏移逐个写；`memory_model` 为 0 或 1 时把保留通道按 8 位、位移 24 填上。

### 跳转

最后 `exit_boot_services()`，再分配 16 页（64KiB）**4GiB 以下**的栈。`PmParams` 只填 `entry = 内核地址 as u32`、`esi = bp_addr as u32`、`stack_top`，其余（`eax/ebx/ecx/edx/edi`）为 0，然后 `arch_enter_32bit`。

需要说清楚：这里交接的是 **32 位保护模式入口**，寄存器约定就是 Linux boot protocol 的 `esi = boot_params`（`code32_start` 指向的代码），没有 64 位入口的寄存器约定。从 32 位到长模式是内核自己的 startup 代码完成的，加载器不参与。

## riscv64：Image

### 头校验与 2MiB 对齐

```rust
pub fn boot(entry: &Entry) -> !
```

文件至少 64 字节，`0x30` 处的 8 字节必须等于 `"RISCV"`（`0x5643534952`），否则 fatal。`0x10` 的 `image_size` 为 0 或大于文件长度时，直接按文件长度处理。`0x08` 的 `text_offset` 这份代码**没有读取也没有使用**，加载地址完全由 2MiB 对齐规则决定，不要按 text_offset 去算。`0x20` 的版本号只用来打印。

分配页数按 `(image_size + 0x1FFFFF + 4095) / 4096` 算，留出一整个 2MiB 的余量，然后 `alloc_pages` 任意地址，实际加载地址是 `(base + 0x1FFFFF) & !0x1FFFFF`，从文件头整段拷过去。RISC-V Linux 要求 Image 落在 2MiB 对齐处，这样内核早期用大页建映射时不用拆页。

### 选设备树与 initrd

DTB 优先用 UEFI 给的 `tables::dtb()`；没有就取 `entry.fdt[0]`，读进新分配的页；两者都没有就 fatal——这里不像 native 那样允许退回 ACPI，Linux/riscv 必须要设备树。initrd 可选，按文件大小分配任意页（不要求 2MiB 对齐），读入并记录起止，FDT 里通过 `/chosen` 传给内核。

### fdt_rebuild

```rust
fn fdt_rebuild(orig_addr, cmdline, have_initrd, initrd_start, initrd_end) -> u64
```

先校验原 FDT 的 `0xD00DFEED` 魔数，以及 `totalsize`、结构块/字符串块/保留区偏移和大小都在文件内。然后按原结构块和字符串块各加 4KiB 的余量分配池缓冲，用 `Builder` 重新走一遍原树：

- 普通节点、属性原样复制；`FDT_NOP` 丢弃；遇到 `FDT_END` 收尾。
- 深度 1 的 `chosen` 节点会被标记。走到它的结束节点时，先跳过原有的 `bootargs`、`linux,initrd-start`、`linux,initrd-end`（GOP 有效时连 `#address-cells`、`#size-cells`、`ranges` 一起跳过），再写入新的：cmdline 非空就写 `bootargs`；有 initrd 就按大端 64 位写 `linux,initrd-start` 和 `linux,initrd-end`。
- GOP 有效时，在 `/chosen` 里额外挂一个 `framebuffer@<地址>` 子节点，`compatible = simple-framebuffer`，`reg` 是地址和大小，再加 `width/height/stride/format`，格式按像素布局推成 `x8r8g8b8`、`x8b8g8r8`、`x2r10g10b10` 之类。
- 原树里没有 `/chosen` 时，在根节点结束前补一个，内容同上。

内存节点不做重建，原样复制；原保留区表也按终止项截出来原样拷贝。输出按“头 40 字节、保留区、结构块、字符串块”排布，重新写 `totalsize`、各块偏移、`size_dt_strings`、`size_dt_struct`，`last_comp_version` 固定 16，`boot_cpuid` 沿用原值。新 DTB 放在新分配的页里，旧的不动。

### 跳转

```rust
crate::arch::riscv64::jump_linux(load, hartid, new_dtb, stack + 16 * 4096)
```

约定是 `a0 = hartid`（来自 RISC-V EFI boot protocol，拿不到就 0）、`a1 = DTB 物理地址`、`sp = 栈顶`、`satp = 0`（MMU 关闭），入口地址放在 `t0` 里 `jr`。同样先 `exit_boot_services()` 再跳，栈是 16 页任意地址。

## 几个容易踩的点

`setup_sects == 0` 不是错误，按 4 个扇区算，这是老内核的约定。setup header 的拷贝长度由 `0x201` 那个字节给出，不是固定值，所以拷贝前先 clamp 到 `0x290`，越界就 fatal。

`init_size` 只在协议版本 `>= 0x20A` 时存在。更老的版本这里按 0 处理，只按 `data_size` 预留，遇到带大 BSS 的老内核可能不够，代码没有额外兜底。

`pref_address` 不是无条件生效：要版本 `>= 0x20A`、可重定位、且值本身 `>= 1MiB` 才采用。不可重定位的内核只按默认 1MiB 试一次，占不到就 fatal，不会去别处找位置。

## 两个分支共同的约束

退出 BootServices 的时机一样：所有文件读取、页分配、boot_params/FDT 填写都做完，最后才 `exit_boot_services()`，之后不再碰任何固件服务。所有内核、initrd、DTB、栈都通过固件分配器拿页，固件不会把加载器自己占着的页再分出来，所以不存在覆盖自身的问题；x86 那个固定的 `0x90000` 零页如果正好被占，`alloc_pages_at` 会失败并自动退到低地址分配。

initrd 的位置两边要求不同：x86 必须塞进 `initrd_addr_max` 以下（没有该字段就 4GiB 以下），因为 32 位入口和内核早期代码只认 32 位地址；riscv 没有这个限制，位置通过 FDT 的 `/chosen` 告诉内核。两边任一步失败都是 fatal，没有回退。
