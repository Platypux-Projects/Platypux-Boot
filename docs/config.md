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

全局键和条目键的区分有点松：`timeout`、`default`、`verify` 在任何位置都按全局处理，哪怕写在条目块里也会改全局值；其余键只有在当前处于条目块内时才生效，块外出现的 `kernel`、`module` 之类会被忽略。块没有闭合也不算错误——后续的键会一直落到最后一个条目里，直到文件结束。

字符串重复赋值时后写的覆盖先写的；`module` 和 `fdt` 是追加语义，各自最多 16 个和 4 个，超出后新值被静默丢弃，不报错也不打印。条目最多 16 个，解析到第 17 个 `entry` 时会打印 `Too many entries` 并直接 `break`，注意这个 `break` 会终止整个文件的解析，后面即使还有合法的全局设置也不会再读。

## 字段表

| 键 | 位置 | 类型 | 含义 | 消费方 |
| --- | --- | --- | --- | --- |
| `timeout` | 全局 | `i32` 秒 | 自动启动倒计时，默认 5 | `menu_select` |
| `default` | 全局 | 索引 | 默认选中项，越界时归 0 | `menu_select` 初值和 Esc 复位 |
| `verify` | 全局 | `auto`/`on`/`off` | 镜像验签策略，也接受 `yes`/`no`/`1`/`0`/`enforce`/`none`，其他值按 `auto` | `secureboot::init` 算模式，`verify::check_file` 执行 |
| `scan` | 全局 | `on`/`off` | 启动时扫描 ESP 上现成的其它引导器（当前是 Windows Boot Manager），默认 `on` | `config::scan_external` |
| `font` | 全局 | 路径 | 拉丁（西文）字体，空表示按 `term::DEFAULT_FONTS` 自己找 | `term::load(ROLE_LATIN)` |
| `font_face` | 全局 | 索引 | 拉丁字体 TTC 集合里的第几个字体，默认 0，越界会被夹到最后一个 | `term::load(ROLE_LATIN)` |
| `font_cjk` | 全局 | 路径 | CJK 字体，空表示按默认路径找（`/boot/font-cjk.ttc` 等） | `term::load(ROLE_CJK)` |
| `font_cjk_face` | 全局 | 索引 | CJK TTC 集合序号，默认 2（Noto 的 SC 那一份） | `term::load(ROLE_CJK)` |
| `font_emoji` | 全局 | 路径 | emoji 字体，空表示按默认路径找（`/boot/font-emoji.ttf` 等） | `term::load(ROLE_EMOJI)` |
| `font_emoji_face` | 全局 | 索引 | emoji TTC 集合序号，默认 0 | `term::load(ROLE_EMOJI)` |
| `font_size` | 全局 | 像素 | 字号的像素高度，0 表示用默认 16 | `term::load` / `term::resize` |
| `console` | 全局 | `fb`/`efi` | 输出走自己画的帧缓冲终端还是固件 ConOut，默认 `fb` | `console::set_backend` |
| `theme` | 全局 | 路径/名字 | 图形菜单主题；空或 `default` 自动找 `/boot/themes/default/theme.txt`，`off` 关闭 | `theme::load` |
| `gpu` | 全局 | `auto`/`gop`/`virtio` | 显示后端：`auto` 先 GOP 后 virtio-gpu；`gop` 只用固件 GOP；`virtio` 只用自带 virtio-gpu 驱动（失败退 GOP），默认 `auto` | `display::init` |
| `title` | 条目 | 字符串 | 菜单显示名 | 菜单绘制 |
| `protocol` | 条目 | 枚举 | `native` / `multiboot2`(或 `mb2`) / `linux` / `chainload`(或 `efi`/`pe`)，其他值算 `native` | `boot_main` 分发 |
| `kernel` / `path` | 条目 | 路径 | 内核文件路径；`chainload` 时是要交出去的 `.EFI` | 各协议各自加载 |
| `cmdline` / `kernel_cmdline` | 条目 | 字符串 | 内核命令行 | native 传给 response；MB2 作为 tag；Linux 作为 boot params |
| `initrd` | 条目 | 路径 | 初始 ramdisk | native、linux；MB2 会把它当额外 module |
| `module` | 条目 | 路径 | 可重复，最多 16 条 | native 的模块表；MB2 的 module 列表 |
| `fdt` / `dtb` | 条目 | 路径 | 可重复，最多 4 条，仅 RISC-V 有意义 | native 的 DTB 列表；linux 取第一条 |
| `paging` | 条目 | `0`/`39`/`48`/`57` | 0 表示自动选择页表级数 | native 建页表前选位宽 |
| `kaslr` | 条目 | `auto`/`on`/`off` | 也接受 `yes`/`no`/`1`/`0`，其他值按 auto | native 决定是否随机化基址 |

`verify` 特意只有全局粒度，没有条目级覆盖：能按条目关掉验签，等于给 Secure Boot 留了个后门。策略与固件 `SecureBoot` 变量的组合、以及每格的具体行为见 `docs/secureboot.md`。

`verify` 的值在解析阶段只做映射，不做合法性校验：`auto` 是默认值，对应"跟随固件 Secure Boot 状态"；写错成 `verify = yes please` 会落到 `auto`，不会报错也不会阻止启动。

数值解析只认十进制数字，遇到第一个非数字字符就停：`timeout = 3s` 会得到 3，`0x10` 得到 0。超过 `i32::MAX` 时钳到 `i32::MAX`。解析器不认负号，所以写 `-1` 实际是 0；`load` 末尾仍会把小于 0 的 timeout 归零，把越界的 `default` 归零，属于兜底。

## 主题：图形菜单

`theme` 指向一份 GRUB2 gfxmenu 风格的 `theme.txt`：桌面壁纸、半透明菜单面板、条目颜色/图标、标题、倒计时标签和进度条都写在里面。语法是原版 `theme.txt` 的实用子集，格式和可用键见 `themes/default/theme.txt` 的注释，解析在 `src/theme.rs`，绘制在 `src/gfxmenu.rs`。

取值规则：留空、`default`、`auto` 会按 `/boot/themes/default/theme.txt` → `/themes/default/theme.txt` → `/EFI/Platypux/themes/default/theme.txt` 依次找；以 `/` 开头当完整路径；其它值当主题名拼到 `/boot/themes/<名字>/theme.txt`；`off`/`none` 关闭图形菜单。找不到主题文件、没有帧缓冲、或一份字体都没装上时，菜单自动退回纯字符版——主题是装饰，不能挡住开机。

壁纸支持 baseline JPEG、8/16 位非隔行 PNG 和未压缩 BMP。渐进式 JPEG 要先转 baseline（`tools/mktheme.sh`），解码器会明确拒绝而不是画一张花屏。`build-image.sh` 会把仓库的 `themes/` 目录整个拷进 ESP 的 `/boot/themes/`。

## 显示：帧缓冲终端

默认不经过固件的 ConOut，而是直接往帧缓冲里写像素（`src/term.rs`）。
好处是字号、颜色、抗锯齿、中文字形全由自己决定，不依赖固件那套 8x16 的
位图字体——真机上固件字体常常丑得没法看，中文字形更是多半缺失。

终端按**角色**装三份字体，一个字符画之前先选角色：

| 角色 | 默认查找路径（依次尝试） | 默认 face |
| --- | --- | --- |
| 拉丁 | `/boot/font.ttf` → `/boot/fonts/AdwaitaMono-*.ttf` → `/EFI/Platypux/font.*` | 0 |
| CJK | `/boot/font-cjk.ttc` → `/boot/fonts/NotoSansMonoCJK-VF.ttc` → `/boot/fonts/NotoSansCJK-Regular.ttc` | 2（Noto 集合里的 SC） |
| emoji | `/boot/font-emoji.ttf` → `/boot/fonts/NotoEmoji-Regular.ttf` → `/boot/fonts/NotoColorEmoji.ttf` | 0 |

```ini
font = /boot/font.ttf            # 拉丁角色；不写按上表默认找
font_cjk = /boot/font-cjk.ttc    # CJK 角色；不写按默认找，找不到中文退拉丁（变豆腐块）
font_emoji = /boot/font-emoji.ttf
font_face = 0
font_cjk_face = 2
font_emoji_face = 0
font_size = 16
```

* 角色选择在 `term::resolve`：emoji 范围的字符优先问 emoji 字体（gid 命中
  才算），东亚宽度字符优先问 CJK，其余先拉丁后 CJK。任何一份没装上都
  不影响启动——只是对应范围的字可能变豆腐块。
* `U+FE0F`（VS16）、`U+200D`（ZWJ）、`U+FE0E` 不自己画，跳过交给前后字符；
  emoji 的位图比格子高，绘制时会裁剪。
* `font_size` 会被夹到 10..32 之间。行高由 `hhea` 的升部+降部算，不写死，
  免得中文一个大字挤到下一行去。

`console = efi` 可以退回固件 ConOut。这个开关存在的意义是应急：某些机器的
GOP 帧缓冲拿不到或者写进去不显示，放一个不用重新编译就能绕开的出口。
`console` 的值只认 `efi`/`firmware`/`conout`，其余一律当 `fb`。

### gpu：显示后端

virtio-gpu 不提供 GOP 帧缓冲，固件在 `-vga none -device virtio-gpu-pci` 这种
机器上根本没有显示输出可给——所以引导器自带了一份 virtio-gpu 驱动
（`src/efi/virtio.rs`，细节见 `docs/efi.md`）。`gpu` 决定用哪个：

```ini
gpu = virtio    # auto / gop / virtio
```

* `auto`（默认）：先要 GOP，没有再试 virtio-gpu。物理机绝大多数走 GOP。
* `gop`：只用固件 GOP，不碰 PCI。
* `virtio`：只用自带驱动；机器上没有 virtio-gpu 时退回 GOP，别让一个
  显示开关吞掉开机画面。

无论走哪条路，下面这行都会打在**最终生效**的后端上，真机排障先看它：

```
Display: /boot/font.ttf [0/0] 85x32 cells of 15x25 px, 65535 glyphs, backend=framebuffer, fb=wb
  fallback: cjk=/boot/font-cjk.ttc emoji=/boot/font-emoji.ttf
```

`fb=` 报的是帧缓冲的实际缓存属性：`wc` 是 GOP 显存改成了 write-combining，
`wb` 是 virtio-gpu——它的"显存"本来就是客户机普通内存，天然 WB，跳过
WC 改造；显示 `uc` 说明改造没成，画面会明显慢，但内容没错。

等宽网格是按 ASCII 里最宽的前进宽度定的，中文字形（前进宽度 1 em）占两格。
所以框线的竖线、菜单高亮的左右边界都是按**格**对齐的——`menu.rs` 里凡是
量宽度的地方都必须走 `cells()`，按字节数或字符数量都会让竖线跑偏。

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

返回 `Some` 时配置已经就绪；返回 `None` 有两种情况：文件读到了但一个合法条目都没有，而且扫描也没找到别的引导器；或者三个路径都读不到文件、扫描也一无所获。

没有 `boot.cfg` 不再是硬失败：`scan = on` 时会去 ESP 上找现成的引导器，找到就当作唯一条目用。这条路径的意义是"引导器先装上，配置以后再说"——装机盘、U 盘、只装了 Windows 的机器都属于这种。单行错误不会导致整体失败：坏 UTF-8 行跳过，未知键忽略，缺 `=` 的行忽略，条目外出现的条目键忽略；`}` 之后只有 `timeout`/`default`/`verify` 仍然生效，其他键没有归属，直接丢弃。

失败时已经写进静态区的部分内容不会回滚，但调用方拿到 `None` 后不会再使用它。`boot_main` 对 `None` 的处理是打印 `No valid /boot/boot.cfg found.` 然后返回，最终由 `efi_main` 打印 `No bootable entry found.` 并停机。

## 链式加载与自动扫描

`protocol = chainload` 的条目不做"把内核塞进内存再跳过去"，而是 `LoadImage` + `StartImage` 把控制权交给另一个 `.EFI`：

```ini
entry "Windows Boot Manager" {
    protocol = chainload
    kernel = /EFI/Microsoft/Boot/bootmgfw.efi
}
```

被加载镜像的验签由固件负责：Secure Boot 开着时 `LoadImage` 自己会拿 `db` 去验，过不了就直接失败，引导器这边不做二次判断（也不能做——那不是我们的签名体系）。镜像正常退出后，`StartImage` 返回它的退出状态，`boot_main` 把这个状态交回 `efi_main`，再由 `efi_main` 还给固件，让固件按 `BootOrder` 继续下一个。

`scan = on`（默认）时，`config::scan_external` 会在解析完配置后检查 `/EFI/Microsoft/Boot/bootmgfw.efi`（以及 `/EFI/BOOT/bootmgfw.efi`），存在就自动追加一条 `chainload` 条目，标题 `Windows Boot Manager`：

- 只按路径去重：配置里已经写了同一个 `kernel` 就不再追加，改标题不会导致重复；
- 条目表满了（16 条）只是不追加，不会报错；
- `scan = off` 可以整体关掉，适合"我只想从自己的菜单启动"的场景。

扫描只发生一次，在菜单出现之前；条目顺序是"配置文件里的在前，扫描出来的在后"，所以 `default` 索引对配置文件里的条目稳定。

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

# 自己画字：中文 TTC，用简体那一份，16 px
font = /boot/font.ttc
font_face = 2
font_size = 16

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
