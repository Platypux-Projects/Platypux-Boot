# 帧缓冲终端（term.rs / font/ / efi/wc.rs、pci.rs、virtio.rs）

引导器不经过固件的 ConOut，自己往帧缓冲里画字。这么做的理由很实际：
固件字体只有 8x16 的英文字模，中文一律缺字，字号改不了，抗锯齿也没有。

```
        boot.cfg                 src/term.rs                src/font/
  font / font_cjk /     ──▶  Term（网格、光标、颜色）  ──▶  Face（表目录、cmap、hmtx）
  font_emoji /              角色 resolve（拉丁/CJK/emoji） ├─ glyf_outline（TrueType）
  font_size / console          │                          ├─ cff_glyph（CFF1，Type 2）
  gpu = auto/gop/virtio        │                          └─ cff_glyph（CFF2，可变字体）
                               ▼                                │
                    帧缓冲像素  ◀──  raster::render（抗锯齿位图）
                    ▲
          src/efi/display.rs ── GOP（固件）或 virtio-gpu（自带驱动，
                                src/efi/pci.rs + src/efi/virtio.rs）
```

真正落到像素上的只有 `term.rs`；`font/` 不管屏幕，只回答"这个字形的轮廓
在哪"和"它多宽"；帧缓冲本身从哪来由 `display.rs` 决定——物理机走固件
GOP，virtio-gpu 这种不给 GOP 的设备走自带驱动。

## 组件

| 文件 | 职责 |
| --- | --- |
| `src/term.rs` | 等宽网格、光标、滚动、16 色属性、字形缓存、三角色字体、直接写帧缓冲 |
| `src/font/mod.rs` | sfnt/TTC 解析、cmap（格式 4/12）、hmtx、glyf 简单+复合字形、CFF1/CFF2 分派 |
| `src/font/raster.rs` | 把轮廓扁平化成折线，按扫描线求覆盖率，输出 8 位抗锯齿位图 |
| `src/font/cff.rs` | CFF1 + CFF2 结构与 Type 2 charstring 解释器（中文 TTC 必需） |
| `src/efi/wc.rs` | 把 GOP 帧缓冲的缓存属性从 UC 改成 WC |
| `src/efi/fs.rs` | `Reader`：按偏移随机读，给字体解析用（不是整文件读进内存） |
| `src/efi/pci.rs` | `EFI_PCI_IO_PROTOCOL` 配置空间访问，给 virtio-gpu 找设备用 |
| `src/efi/virtio.rs` | 自带的 virtio-gpu 驱动：PCI 枚举 → virtqueue → 2D 资源 → transfer/flush |
| `src/efi/display.rs` | 显示后端选择：GOP 还是 virtio-gpu，见 `docs/efi.md` |

字体是**按需随机读**的：一个 NotoSansCJK 有 19 MB，全读进内存太浪费，而且
引导器没有通用堆。`fs::Reader` 实现了 `font::Source`，`read_at(off, buf)`
每次只读需要的那几十个字节。

## 三份字体，按角色装

终端默认装**三份**字体，一个字符画之前按角色选：

| 角色 | 常量 | 默认查找路径（依次尝试） | 默认 face |
| --- | --- | --- | --- |
| 拉丁 | `ROLE_LATIN` | `/boot/font.ttf` → `/boot/fonts/AdwaitaMono-*.ttf` | 0 |
| CJK | `ROLE_CJK` | `/boot/font-cjk.ttc` → `/boot/fonts/NotoSansMonoCJK-VF.ttc` | 2（SC） |
| emoji | `ROLE_EMOJI` | `/boot/font-emoji.ttf` → `/boot/fonts/NotoEmoji-Regular.ttf` | 0 |

`resolve(c)` 的优先级：emoji 范围的字符先问 emoji 字体，东亚宽度字符先问
CJK，其余先拉丁；候选字体里 `gid == 0`（缺字）就落到下一优先级。任何一份
没装上都不影响启动——`term::init` 装不上 CJK 时让拉丁顶上（中文变豆腐块
但西文正常），emoji 缺了照样用单色字形凑合。

三份字体各自有独立的 `fs::Reader` + `Face`（`READERS` 静态槽），配置里的
`font_cjk`/`font_emoji` 键可以覆盖默认路径。`U+FE0F`（VS16）、`U+200D`
（ZWJ）、`U+FE0E` 不自己画，直接跳过；emoji 位图比格子高，绘制时裁剪。

## TTC

`.ttc` 是字体集合，头部是 `ttcf` + `numFonts` + 偏移表，每个偏移指向一份
完整的 sfnt 表目录。`Face::open(src, index)` 把 `.ttf` 当成"只有一份字体
的集合"，索引越界时夹到最后一个，所以同一个代码路径能吃两种文件。

`NotoSansCJK-Regular.ttc` 里是 JP/KR/SC/TC/HK 等 10 份，`font_face = 2` 才是
简体中文那一份。选错 face 不会崩，只是"直/骨"这类字的字形是日式的。
`NotoSansMonoCJK-VF.ttc` 是 5 个 face（JP/KR/SC/TC/HK），全是 CFF2。

## 三条轮廓路径

sfnt 的轮廓存在两处之一，`Face::open` 据此选路面：

* **TrueType**：有 `glyf` + `loca` + `head` + `maxp`。坐标是 16 位整数，
  曲线是**二次**贝塞尔，用 `endPtsOfContours` + flag/x/y 增量编码，
  复合字形靠 `MORE_COMPONENTS` 链。
* **CFF1（PostScript）**：Adobe 系中文 TTC（Noto/Source Han）都是 `OTTO`
  加 `CFF ` 表，没有 `glyf`。坐标是 charstring 里的一串相对指令，曲线是
  **三次**贝塞尔。
* **CFF2（OpenType 可变字体）**：表标签 `CFF2`。NotoSansMonoCJK-VF 全家
  都是它。轮廓解释器和 CFF1 共用一套 Type 2 代码，但**外围结构完全不同**，
  见下一节。

判断条件是 `glyf_off == 0 || loca_off == 0` 走 CFF 分支，再看表标签是
`CFF ` 还是 `CFF2`。这一步不做的话，中文一个都画不出来——这也是这套
代码里最容易白忙半天的地方。

## CFF 的坑

Type 2 charstring 的解释器不长，但下面几条错了都表现为"字形全空"，
而且错法和现象之间没有任何提示：

* **INDEX 顺序是 Header → Name → Top DICT → String → Global Subr**。
  Top DICT 排在 String 前面，反过来写会一路读成垃圾。
* **转义算子 `12 x` 里的 x 是字节值**。规范写"12 36"是十进制 36，字节就是
  `0x24`。把 `0x0c24` 写成 `0x0c36` 的后果是 CID 判定失败、FDArray 拿不到、
  局部 subr 全丢。
* **Font DICT 里 Private 的偏移是相对 CFF 表起点**，不是相对 Font DICT
  自己。按后者算读到的是一堆看起来"像 DICT"的垃圾，Private 里没有 `19`
  （Subrs），于是所有用局部 subr 的字形都画不出来。中文常用字往往把轮廓
  直接写在 charstring 里，拉丁字母反而全走 subr——所以这个 bug 的表象是
  "中文好好的，英文全是空的"。
* **Private DICT 里 `19`（Subrs）的偏移是相对 Private DICT 起点**。
  这条和上一条基准不同，别记混。
* **`callsubr` 只弹出索引这一个操作数**。前面的操作数（通常是宽度）要留给
  subr 里的算子。把索引一起带进去的话，`hmoveto` 之后残留的那个 subr 号会
  被当成坐标增量，字形会整体平移几十个单位——小字号下只表现为"字飘了一点"，
  很难看出来。
* **宽度的识别**：charstring 里宽度是可选的，只出现在第一个清栈算子上。
  判据是操作数个数：`hstem/vstem/hintmask` 为奇数说明第一个是宽度；
  `rmoveto` 3 个、`hmoveto/vmoveto` 2 个说明第一个是宽度。宽度本身引导器
  用不上（终端是等宽网格），丢掉即可。
* **subr 嵌套最深到 6 层**（charstring → subr → gsubr → subr → gsubr …），
  缓冲按层分配，8 层 16 KiB 静态空间。

`Face::cff_fd`、`Face::cff_fd_subrs`、`Face::cff_charstring` 是查这些问题用的
诊断口：它们直接报出"这个字形归哪个 Font DICT 管、局部 subr 在哪、原始
charstring 有几个字节"，比对着规范猜快得多。

## CFF2 的坑

CFF2 的轮廓解释器和 CFF1 共用，但外围结构几乎每一条都不同。第一版按
CFF1 的直觉写，五个坑全踩了一遍：

* **INDEX 的 count 是 Card32**，不是 CFF1 的 Card16。这是最大的坑：count
  读成 0，FDArray/CharStrings 全空，字形渲染失败或乱码，而报错位置离真正
  原因很远。
* **没有 Name/String INDEX，Top DICT 是裸 DICT 数据**。Header 是
  `major=2`、`hdrSize` @2、`topDictLength`（Card16）@3；Top DICT 从
  `hdrSize` 起长 `topDictLength` 字节，后面紧跟 Global Subr INDEX。
  按 CFF1 的顺序找 Name INDEX 一路读成垃圾。
* **DICT 算子范围扩大**：`0x18`（vstore）、`0x19`（maxstack）是 CFF2 的
  真算子，而 CFF1 里这些值只会出现在数字编码里。`dict_walk` 必须知道
  版本，否则 vstore 被当数字吞掉。
* **blend 算子（16）**：栈上是 `n` 个默认值 + `n×k` 个增量 + `n`，
  `k` 是当前 `vsindex` 的区域数。不套变体时只需保留前 `n` 个默认值——
  靠栈深猜增量个数会算错，'A' 的包围盒能宽出一倍。
* **ItemVariationStore 前面挂了一个 Card16 长度字段**，跳过它再读
  format，否则 format 读成 30。
* **charstring 里没有宽度前缀**（宽度在变体里），所有"第一个操作数是
  宽度"的判定都要用 `!cff2` 拦住；`15`（vsindex）和 `16`（blend）要按
  CFF2 语义处理。
* **栈上限是 513，不是 CFF1 的 48**。blend 一次压几十个操作数，而且
  blend 之间栈不清空（前一个 blend 留下的默认值会和下一个的操作数
  累积在一起），NotoSansMonoCJK-VF 的字形栈深实测能到 57。按 CFF1 的
  48 分配的话，超限的数字被静默丢弃，blend 从栈顶读到的 n 是错的，
  栈被剪错位，之后**整段笔画的坐标全部飞掉**——表象就是"某些汉字缺
  一笔"（"试"的右侧竖钩、"第"的竖弯钩整笔消失），而其余笔画完好，
  包围盒也只差 1 像素，非常难查。靠 `StackMax`（算子 `12 22`）声明的
  值不可信——字体没写它，规范默认 513，按 513 分配（4 KB 静态）。

诊断口 `vstore_info()` 报 ItemVariationStore 的区域数，`blend` 的 `k`
就来自它——包围盒突然变宽/变窄时先看这里。

## 光栅化

* 坐标统一用 16.16 定点：整数部分像素，小数部分亚像素。字体单位先按
  `px * 65536 / unitsPerEm` 缩放，y 轴翻转（字体里 y 向上，屏幕向下）。
* 曲线先扁平化成折线：步数按控制多边形的曼哈顿长度定（0.5 像素一步），
  二次 1..16 段、三次 2..24 段。小字号下这已经看不出折线。
* 覆盖率：每像素纵向 4 行子采样，横向解析求交（`add_span` 按 1/256 像素
  累加），非零环绕（CFF 和 TrueType 都用非零，不用奇偶）。
* 覆盖率缓冲区必须**紧凑存放** `rows × w`。按最大宽度 `MAX_W` 步长写、按
  真实宽度读，位图会被撕成隔行有条纹——这个 bug 看起来像"字体坏了"，
  其实是索引算错。

字形大于 32x32 像素时直接放弃（返回 `None`），画进格子也是糊的。

## 终端

等宽网格：ASCII 的格宽取 `M W m w @ 0` 里最宽的前进宽度，中文字形前进宽度
是 1 em，按东亚宽度粗分（`is_wide`）占两格。行高由 `hhea` 的
`ascender + |descender|` 算，不写死 1.2 em——中文的升降部比拉丁大得多。

* **字形缓存** 128 槽环形，覆盖度位图存在 `arena` 里，避免重复光栅化。
  菜单上用的字远少于 128 个。
* **滚动**用 `core::ptr::copy` 把整个像素区上移一行，再清出最后一行。
* **颜色**沿用 EFI 属性字节：低 4 位前景、高 4 位背景，查 16 色 VGA 调色板。
  这样 `menu.rs` 里 `0x07`/`0x70` 这些老常量原样能用。
* 所有入口（`puts`/`clear`/`set_color`/`set_cursor`/`columns`/`rows`）都按
  `console::backend()` 分发：走帧缓冲时转给 `term`，否则转给固件 ConOut。
  有一条路径没分发到，就会出现"一半文字在屏幕上、一半在固件缓冲区里"。

排版有个硬性要求：**量宽度只能按格数**。`menu.rs` 里的 `cells()` 把 CJK 算
两格，按字节数（UTF-8 一个汉字 3 字节）会宽出一大截，按字符数会让右竖线
跑到框外。

## write-combining

固件把显存映射成 UC：写一个像素就是一次总线事务，画一整屏几十万次。
`efi/wc.rs` 通过 `gEfiCpuArchProtocolGuid` 的 `SetMemoryAttributes` 把这段
范围改成 `EFI_MEMORY_WC`，让 CPU 把相邻写合并成突发。

* 属性按页生效，两端各向外对齐到 4 KiB，别让最后一行像素落在范围外。
* 失败不算错误：功能照旧，只是慢。`wc::enabled()` 记下结果，`Display:` 那行
  会打 `fb=wc` 或 `fb=uc`。
* 不能直接改 MTRR：固件已经按 UC 记在 MTRR 里，得由它自己拆。

即便如此，**别每帧重绘整屏**。菜单倒计时每秒 tick 一次，如果每次都
`clear()` + 全量重画，在慢设备上一帧画不完一帧，屏幕会永远停在半帧上
（表现为"下半截时有时无"）。所以 `draw_status` 单独负责那一行，tick 时
只重画它；只有选中项变了才整屏重画。

## 测试

* `tests/fontrender.sh`：宿主侧渲染固定字符集，比对包围盒与前进宽度。
  期望值是先和 fontTools 的解释器逐个字符对齐、确认无偏差之后才钉下来的，
  所以挂掉基本就是真回归。三条路径都覆盖：CFF1（NotoSansCJK）、CFF2
  （NotoSansMonoCJK-VF，blend 只取默认实例）、glyf（AdwaitaMono）。
  字符集里特意收了"第/试/启动"这几个真实踩过栈坑的字，它们不会被
  `vstore_info` 这类度量诊断暴露，只有像素级别的抓屏能看出来。
* `tests/fbconsole.sh`：OVMF 里真启一遍，从 QEMU 监视器 `screendump` 抓屏，
  逐像素断言"画面有字、字分布在多行、颜色数够多（有抗锯齿）、而且连拍两张
  墨迹量接近（没有停在半帧上）"。五个用例：GOP 帧缓冲菜单、`console = efi`
  退回 ConOut（串口断言 `Display:` 行）、无字体兜底、三份默认字体
  （`fallback: cjk=... emoji=...`）、`gpu = virtio` + `-device
  virtio-gpu-pci` 的 virtio-gpu 端到端（画面完全由自带驱动画出）。
  验证截图钉在 `tests/artifacts/`。

前者能定位"哪个字形错了"，后者能定位"整条链路通不通"，两个都得有：光有
单元测试证明不了固件真的把像素显示出来了。
