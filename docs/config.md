# boot.cfg 解析（config.rs）

这个模块把引导盘上的文本配置读成一份内存里的 `Config`，入口是 `config::load`，由 `proto::boot_main` 在显示菜单之前调用一次。它只做解析和基本归一化，不检查 kernel 文件是否存在、ELF 是否可加载；路径写错了要等 `native::boot`、`multiboot2::boot` 或 `linux::boot` 真正去读文件时才会报错。

## 文件从哪里读

```rust
fn load_config_text() -> Option<fs::Blob>
```

按 `/boot/boot.cfg`、`/boot.cfg`、`/EFI/BOOT/boot.cfg` 的顺序依次尝试，第一个能整个读出来的就用，并通过 `kprint!` 打印实际命中的路径。三个位置都没有时返回 `None`，`load` 随之失败。文件由 `fs::load_alloc` 读入池内存，`Blob` 在解析结束后释放。

## 语法

一行一条指令，没有续行。`#` 到行尾的内容先被砍掉再做 trim，所以值里不能出现 `#`，也没有转义写法。行首尾的空格、制表符和 `\r` 会被去掉；空行跳过。

条目用 `entry "标题" {` 开启，`}` 关闭。`entry` 之后必须紧跟空格、制表符、双引号或 `{`，否则不认为是条目开头。标题可以带双引号也可以不带；同一行的 `{` 会被截掉。块内还可以用 `title = ...` 再覆盖一次标题。没写标题时自动生成 `Entry <序号>`，序号从 0 开始。

键值行按第一个 `=` 切开，键和值各自 trim，值两侧成对的双引号会被剥掉（只剥一层，且要求首尾都是 `"`）。不含 `=` 的行、以及无法按 UTF-8 解码的行直接跳过，不影响后面的内容。

全局键和条目键的区分有点松：`timeout` 和 `default` 在任何位置都按全局处理，哪怕写在条目块里也会改全局值；其余键只有在当前处于条目块内时才生效，块外出现的 `kernel`、`module` 之类会被忽略。块没有闭合也不算错误——后续的键会一直落到最后一个条目里，直到文件结束。

字符串重复赋值时后写的覆盖先写的；`module` 和 `fdt` 是追加语义，各自最多 16 个和 4 个，超出后新值被静默丢弃，不报错也不打印。条目最多 16 个，解析到第 17 个 `entry` 时会打印 `Too many entries` 并直接 `break`，注意这个 `break` 会终止整个文件的解析，后面即使还有合法的全局设置也不会再读。

## 字段表

| 键 | 位置 | 类型 | 含义 | 消费方 |
| --- | --- | --- | --- | --- |
| `timeout` | 全局 | `i32` 秒 | 自动启动倒计时，默认 5 | `menu_select` |
| `default` | 全局 | 索引 | 默认选中项，越界时归 0 | `menu_select` 初值和 Esc 复位 |
| `title` | 条目 | 字符串 | 菜单显示名 | 菜单绘制 |
| `protocol` | 条目 | 枚举 | `native` / `multiboot2`(或 `mb2`) / `linux`，其他值算 `native` | `boot_main` 分发 |
| `kernel` / `path` | 条目 | 路径 | 内核文件路径 | 三种协议各自加载 |
| `cmdline` / `kernel_cmdline` | 条目 | 字符串 | 内核命令行 | native 传给 response；MB2 作为 tag；Linux 作为 boot params |
| `initrd` | 条目 | 路径 | 初始 ramdisk | native、linux；MB2 会把它当额外 module |
| `module` | 条目 | 路径 | 可重复，最多 16 条 | native 的模块表；MB2 的 module 列表 |
| `fdt` / `dtb` | 条目 | 路径 | 可重复，最多 4 条，仅 RISC-V 有意义 | native 的 DTB 列表；linux 取第一条 |
| `paging` | 条目 | `0`/`39`/`48`/`57` | 0 表示自动选择页表级数 | native 建页表前选位宽 |
| `kaslr` | 条目 | `auto`/`on`/`off` | 也接受 `yes`/`no`/`1`/`0`，其他值按 auto | native 决定是否随机化基址 |

数值解析只认十进制数字，遇到第一个非数字字符就停：`timeout = 3s` 会得到 3，`0x10` 得到 0。超过 `i32::MAX` 时钳到 `i32::MAX`。解析器不认负号，所以写 `-1` 实际是 0；`load` 末尾仍会把小于 0 的 timeout 归零，把越界的 `default` 归零，属于兜底。

## CString\<N\> 为什么定长

```rust
pub struct CString<const N: usize> {
    buf: [u8; N],
    len: usize,
}
```

配置文件里的路径和命令行最终要交给内核或固件，必须是 NUL 结尾的连续字节，同时引导器没有通用堆分配器可用（只有 UEFI 池和页分配）。用 `[u8; N]` 内联存放，既避免了分配失败的分支，也不会泄漏。长度上限沿用 C 版本：标题 80、路径 256、命令行 512，和 `Entry` 的实际字段一一对应。

`set` 最多复制 `N - 1` 字节，然后强制在 `buf[n]` 写 0，所以任何时刻 `as_ptr()` 返回的缓冲区都是 NUL 结尾的；`len` 记录有效字节数，不含这个 0。`new()` 把整个数组清零，空串天然就是首字节 0。`as_str()` 只读前 `len` 字节。

有一个细节值得知道：截断是按字节做的。如果超长字符串恰好在某个多字节 UTF-8 字符中间被切断，`as_str()` 的 `from_utf8` 会失败并返回空串，而不是返回前缀。纯 ASCII 路径不会遇到，中文标题写满 79 字节附近时要注意。

`as_ptr()` 暴露的是 `buf` 起始地址，配合 `len()` 可以拿到长度；不要假设缓冲区后面还有额外空间。`len()` 单位是字节，不是字符数。

## Entry::clear 的用途

```rust
pub fn clear(&mut self)
```

把条目所有字段恢复默认值，包括标题、协议、页表级数、KASLR、各路径、`cmdline`、`fdt` 和 `modules` 数组以及两个计数。`load` 一开始对全部 16 个槽位各调一次，保证复用的静态内存在上一次解析后不残留旧数据；每遇到新的 `entry` 又对目标槽位调一次。

它存在的原因是不想在栈上构造 `Entry`/`Config` 的临时值。整个 `Config` 大约 100 KiB，`Entry::new()` 虽然也是 `const fn`，但直接赋值仍可能生成一块大临时对象；原地逐字段复位没有这个问题。配合下面说的静态区放置，任何 `*cfg = Config::new()` 式的复位都会整块复制 100 KiB，`clear` 则把开销压到只写必要字段。`Entry::new()` 只在 `Config::new()` 的常量初始化里用，正常运行路径走的是 `clear`。

## 解析失败与边界处理

`load` 的签名是：

```rust
pub fn load() -> Option<&'static mut Config>
```

返回 `Some` 时配置已经就绪；返回 `None` 只有两种情况：三个路径都读不到文件，或者文件读到了但一个合法条目都没有（`entry_count == 0`）。单行错误不会导致整体失败：坏 UTF-8 行跳过，未知键忽略，缺 `=` 的行忽略，条目外出现的条目键忽略；`}` 之后只有 `timeout`/`default` 仍然生效，其他键没有归属，直接丢弃。

失败时已经写进静态区的部分内容不会回滚，但调用方拿到 `None` 后不会再使用它。`boot_main` 对 `None` 的处理是打印 `No valid /boot/boot.cfg found.` 然后返回，最终由 `efi_main` 打印 `No bootable entry found.` 并停机。

## 为什么放在 SyncCell\<MaybeUninit\<Config\>\> 里

```rust
static CFG: SyncCell<MaybeUninit<Config>> = SyncCell::new(MaybeUninit::uninit());
```

两个考虑。第一，`Config` 必须可变，但 Rust 的 `static mut` 引用规则很别扭，`SyncCell` 用 `UnsafeCell` 加一个「单线程」的 unsafe 承诺，把这个全局状态显式化；引导器只有一个 CPU 上下文，固件回调也是同步的，所以这个承诺成立。

第二，静态区里写 `SyncCell::new(Config::new())` 等于声明了一个很大的显式初值，编译器未必会把它整个消成 `.bss`，保守情况下整块 100 KiB 的零值会落在 `.data`，EFI 镜像文件随之变大，固件加载时还得把这部分读进来。换成 `MaybeUninit::uninit()` 后就没有初值需要物化，静态对象按未初始化处理落在 `.bss`，不占文件体积；反正 `load` 第一次使用前会把所有字段显式复位，未初始化状态不会被读到。`load` 通过 `CFG.as_mut().as_mut_ptr()` 拿到 `&'static mut Config`，不构造、不析构，多次调用会复用同一块内存（单线程下可以接受，但不要同时持有两次 `load` 的返回值）。

## 一份完整的示例

```ini
# 全局设置
timeout = 3
default = 0

entry "Platypux Kernel" {
    protocol = native
    kernel = /boot/platypux-kernel.elf
    module = /boot/vfs.elf
    module = /boot/tmpfs.elf
    cmdline = "console=fb0 loglevel=info"
    initrd = /boot/initramfs.cpio
    paging = 48
    kaslr = auto
}

entry "Linux fallback" {
    protocol = linux
    kernel = /boot/vmlinuz
    initrd = /boot/initrd.img
    cmdline = "root=/dev/ram0 console=ttyS0"
    fdt = /boot/board.dtb
}

entry "Multiboot2 demo" {
    protocol = mb2
    kernel = /boot/demo.elf
    module = /boot/data.bin
    cmdline = "demo=1"
}
```

上面的 `kaslr`、`paging`、`fdt` 只有 native 或 RISC-V 对应路径会实际使用；写在不相关的协议条目里不会报错，只是没人读。`module` 数量超过 16、`fdt` 超过 4、条目超过 16 都会被截断或中止解析，排配置时留意这些硬上限。
