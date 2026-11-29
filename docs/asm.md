# 汇编桩与链接脚本

Rust 部分不碰机器相关的启动细节。PE 头、入口的第一条指令、页表切换、退出长模式这几件事由 `asm/` 下的汇编完成，镜像的内存布局由 `link/` 下的脚本决定。这一篇按文件讲清楚它们各自承担什么、和 Rust 侧怎么对接。

## asm/pe.S —— PE32+ 头

x86_64 与 riscv64 共用同一个源文件，机器类型靠预处理选择（`PE_MACHINE`：`0x8664` / `0x5064`）。整个头被写进 `.pe_header` 段，链接脚本把它放在镜像最前面 0x1000 字节内。

头的形状是固定 0xF0 字节的可选头加三个 40 字节节表项，末尾用 `.fill` 补到 0x1000。字段填写遵循一条原则：所有引用链接期符号的位置都直接写 RVA（符号值本身就是 RVA，因为镜像按 0 链接），不产生重定位项，因此镜像内容和加载基址无关。

关键字段：

| 字段 | 值 |
| --- | --- |
| `ImageBase` | 0，表示可加载到任意地址 |
| `Subsystem` | 10（`IMAGE_SUBSYSTEM_EFI_APPLICATION`） |
| `SectionAlignment` / `FileAlignment` | 都是 0x1000 |
| `SizeOfHeaders` | 0x1000 |
| `SizeOfImage` | `pe_image_size`，含末尾 `.bss` |
| `AddressOfEntryPoint` | `pe_entry_rva`，等于 `_start`（0x1000） |
| `DllCharacteristics` | 0 |
| `NumberOfRvaAndSizes` | 16，只有索引 5 有值 |

三个节：`.text`（`0x60000020`，代码+可执行+可读）、`.rodata`（`0x40000040`）、`.data`（`0xC0000040`，VirtualSize 覆盖其后的 `.rela.dyn` 与 `.bss`，RawSize 只覆盖文件里真实存在的那部分）。

数据目录索引 5（基址重定位）指向 `.rodata` 开头的 12 字节假重定位块：`PageRVA = 0`、`BlockSize = 12`，内容是一条 `IMAGE_REL_BASED_ABSOLUTE`。它只是为了让固件认可"这是可重定位镜像"（`ImageBase = 0` 时固件要求存在重定位目录），实际不移动任何字节——真正的重定位由 `_start` 自己做，见 `docs/entry.md`。

这个假重定位块所在的 `.dummy_reloc` 段没有任何符号引用，链接时必须 `KEEP`，否则 `--gc-sections` 会把它回收，重定位目录就指到真实的 `.rodata` 数据上，固件校验 `BlockSize` 失败，在 `LoadImage` 阶段直接返回 `Load Error`。这是本项目最容易踩的一个坑。

## asm/x86_64/start.S —— x86_64 入口

固件按 Microsoft x64 约定调用 PE 入口：`rcx` = ImageHandle、`rdx` = SystemTable。Rust 的 `extern "C"` 在 x86_64 上是 SysV 约定（`rdi`/`rsi`），所以必须先做一次转换。

流程：

1. `cld`，压栈保存 `rbx/rbp/r12..r15`（SysV 的被调用者保存寄存器）。
2. 参数挪到 `r12/r13`，因为后面清 BSS 会用到 `rcx`。
3. 用 `lea _start(%rip)` 减 0x1000 得到加载偏移，存在 `r15`。这一步成立的前提是镜像以 0 为基址链接、`_start` 恰好位于 0x1000，链接脚本里有断言保证。
4. 清零 `_bss_start.._bss_end`。`rep stosb` 需要 `rdi` 指向起点、`rcx` 为长度、`al` 为 0。
5. 遍历 `_rela_start.._rela_end`，每项 24 字节（`r_offset` / `r_info` / `r_addend`）。只处理 `R_X86_64_RELATIVE`（8）和 `R_X86_64_64`（1）：前者把 `r_addend + bias` 写到 `r_offset + bias`，后者再加一次符号值（本镜像里实际不出现，保留是为了兼容）。其它类型跳过。
6. 把 `r12/r13` 放进 `rdi/rsi`，`andq $-16, %rsp` 对齐栈，`call efi_main`。
7. 若 `efi_main` 真的返回，恢复寄存器并 `ret` 回固件，返回值留在 `rax`（即 `EFI_STATUS`）。

`efi_main` 来自 Makefile 链接进来的 `bootloader-x86_64.a`，所以符号名必须精确匹配且不能被 mangle。

## asm/riscv64/start.S —— riscv64 入口

语义和 x86 版一致，差别只在寄存器约定：UEFI 的 LP64 直接把参数放在 `a0/a1`，和 Rust 的 C ABI 相同，不需要转换；但中间要清 BSS 和重定位，所以仍先存到 `s0/s1`。

重定位项同样是 24 字节，处理 `R_RISCV_RELATIVE`（3）和 `R_RISCV_64`（2）。类型字段在 `r_info` 的低 32 位，汇编里用 `slli 32` / `srli 32` 取出。

同一个文件里还有 `riscv_zkr_probe_trap`，给 `arch::riscv64::probe_seed_csr` 临时接管 `stvec` 用：它把 `sepc` 加 4 跳过触发的 4 字节 `csrrw`，然后把 `zkr_trap_flag` 置 1，`sret` 返回。

这个函数必须 `.balign 4`。`stvec` 的 `BASE[1:0]` 是 MODE 字段，必须为 0（Direct）。入口地址只按 2 字节对齐时写进去的值 MODE 位会是 2（保留值），QEMU 等实现会直接忽略这次写入，非法指令继续交给固件的 trap handler，导致固件在 S 模式下崩溃。表现是"探测 Zkr 把固件打挂了"。

## asm/x86_64/jump.S —— 交接

两个函数，都在 `.text` 段。

### arch_x86_64_jump

```c
void arch_x86_64_jump(uint64_t entry, uint64_t cr3, uint64_t stack);
```

`rdi` = 入口虚拟地址，`rsi` = 页表根，`rdx` = 新栈顶。

`cli` 关中断，写 `cr3` 切页表，用自带的 `gdt64` 重新 `lgdt`，然后通过 `push 0x08` + `lretq` 跳到 64 位代码段继续执行——远返回是唯一能在长模式下安全重载 `cs` 的方式。之后把 `ds/es/ss` 设成 0x10、`fs/gs` 清 0，`rsp` 换成新栈，`rbp` 清零，`jmp *%rdi` 进内核。

`cr4` 完全不碰，LA57 状态沿用固件留下的值；页表位数在 `arch::x86_64::build_page_tables` 里已经按当前 `cr4.LA57` 选好了。

### arch_enter_32bit

```c
void arch_enter_32bit(const struct PmParams *params);
```

`rdi` 指向 `PmParams`，字段顺序和汇编里的偏移严格对应：

| 偏移 | 字段 | 去向 |
| --- | --- | --- |
| 0 | `entry` | 压栈后 `ret` 跳转 |
| 4 | `eax` | `eax` |
| 8 | `ebx` | `ebx` |
| 12 | `ecx` | `ecx` |
| 16 | `edx` | `edx` |
| 20 | `esi` | `esi` |
| 24 | `edi` | `edi` |
| 28 | `stack_top` | `esp` |

顺序上有一处不能改：先 `lgdt` 装 32 位 GDT 并用远返回切进 32 位兼容代码段，**之后**才清 `cr0.PG`。如果先关分页，CPU 立刻按 32 位解码后续指令，远返回前那几条 `pushq`/`leaq` 会被错误解释。关完分页再清 `cr4.PAE` 和 `EFER.LME`，彻底退回传统 32 位保护模式，`lidt` 装一个全零 IDT（32 位下中断全关，只是避免 IDT 指针悬空）。

最后把 `PmParams` 里的寄存器值装好，入口地址压到新栈上再 `ret`——这样 `ebp` 和没用到的寄存器可以保持 Linux 32 位引导协议要求的 0，不必为了跳转污染 `eax`。

GDT 和 IDT 描述符放在 `.data` 段，都是静态常量：

- `gdt64`：0x08 是 `0x00AF9A000000FFFF`（64 位代码，L=1），0x10 是 `0x00CF92000000FFFF`（数据）
- `gdt32`：0x08 是 `0x00CF9A000000FFFF`（32 位代码，D=1），0x10 是数据

## asm/x86_64/bios.S —— legacy BIOS 扇区

`.code16`，只用于 `make iso` 生成的混合 ISO。UEFI 固件走 El Torito 的 EFI 项启动真正的引导器；legacy BIOS 会执行这个扇区。

它做三件事：用 `INT 10h` 清屏（黑底灰字），打印两行提示（第一行亮红，属性 0x0C），等回车后跳 `0xFFFF:0x0000` 复位。字符输出同时镜像到 COM1（`outb` 到 0x3F8），无显示环境下也能看到内容。

自己的 `puts` 只认 `\r` 和 `\n`，不支持其它控制字符；光标位置用 `pos` 这个 word 保存，低字节列、高字节行，列到 80 手动折行——不依赖 BIOS 滚屏。

文件末尾 `.org 510` 放 `0xAA55`，`.org 2048` 补齐到 2048 字节，对应 El Torito 的 4 个扇区。Makefile 里链接完会检查大小必须恰好 2048。

## link/x86_64.ld 与 link/riscv64.ld

两个脚本布局相同，只是符号名和架构约束不同。整体是"地址 0 起、按页推进"：

```
0x0000   .pe_header   PE 头（0x1000 字节）
0x1000   .text        pe_text_rva / pe_entry_rva = _start
         .rodata      pe_rodata_rva / pe_dummy_reloc_rva 在最前面
         .data        pe_data_rva，.data.rel.ro* 最先
         .rela.dyn    _rela_start / _rela_end
         .pad         补齐到页边界，pe_data_rawsize
         .bss         _bss_start / _bss_end，不计入文件
         pe_image_size / pe_data_vsize
```

几条必须保留的约束：

- `.dummy_reloc` 必须 `KEEP`，理由见上文 `asm/pe.S`。
- `*(.data.rel.ro)` / `*(.data.rel*)` 要排在 `.data` 最前面并且落在可写段里。Rust 会把含指针的只读数据放这里，自举重定位要就地改写这些指针，放进真正只读的 `.rodata` 会在运行时写保护页。
- `.rela.dyn` 必须在 `.bss` 之前、`.pad` 之内，这样它跟着 `.data` 的 RawSize 一起被加载。放在 `.bss` 后面就不会进文件。
- `/DISCARD/` 里扔掉 `--gc-sections` 之后仍可能残留的东西：`.eh_frame`、`.note.*`、`.interp`、`.comment`、`.dynamic`、`.dynsym`/`.dynstr`/`.hash`、`.relr.dyn`、`.plt`、`.llvm_addrsig`、`.llvm.call-graph-profile`、`.riscv.attributes`。少扔一个都可能让 `objcopy -O binary` 把不该进镜像的内容带进去。
- 末尾三个断言：`.text` 非空、`.rodata` 非空、`.data` 的 RawSize 按页对齐、`_start == 0x1000`。最后一条是 `start.S` 里"减 0x1000 得加载偏移"的前提，改了布局就必须一起改。

`pe_*` 这一组绝对符号全部由 `asm/pe.S` 消费，改脚本里的顺序或者名字，PE 头就会描述错自己的镜像。

## link/bios-x86_64.ld

0x7C00 起始、单个 `.text`、`--oformat=binary` 直出二进制。没有 PE 头，也没有重定位。
