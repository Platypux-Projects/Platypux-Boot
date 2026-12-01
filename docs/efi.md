# UEFI 绑定层

`src/efi/` 是固件接口的唯一封装：类型、状态码、GUID、协议结构、内存分配、文件读取、GOP 和配置表都从这里出。上层 `proto/`、`elf.rs`、`menu.rs` 不直接碰固件指针，全部经过这层；`lib.rs` 在 `efi_main` 里按顺序初始化各个子模块。

## mod.rs：类型、状态码、GUID、内存类型

### 类型别名与调用约定

```rust
pub type Boolean = u8;
pub type Char16 = u16;
pub type EfiHandle = *mut c_void;
pub type EfiEvent = *mut c_void;
pub type EfiStatus = usize;
pub type EfiPhysicalAddress = u64;
pub const EFI_PAGE_SIZE: u64 = 4096;
```

所有结构体都是 `#[repr(C)]`，字段顺序与 UEFI 规范逐字段对应，不能重排、合并或省略占位字段。`EfiBootServices` 里 `handle_protocol` 后面的 `reserved: *mut c_void` 就是规范里的保留槽，删掉它会让后面所有函数指针整体错位，调用时跳到错误地址。

固件回调统一声明为 `unsafe extern "efiapi" fn(...)`。`efiapi` 在 x86_64 上展开成 Microsoft x64 约定（前四个参数在 `rcx/rdx/r8/r9`，调用者负责 32 字节影子空间），在 riscv64 上就是标准 LP64。不要把它写成 `extern "C"`，x86_64 上两者不兼容。`blt` 这类参数很多的回调只声明了签名、没有调用，变参版本同理。

### EfiStatus 的判定

```rust
pub fn failed(status: EfiStatus) -> bool {
    (status as isize) < 0
}
```

错误码由 `encode_error(code)` 生成：最高位为 1，低位是错误号。已定义的常量有 `EFI_SUCCESS`(0)、`EFI_LOAD_ERROR`、`EFI_INVALID_PARAMETER`、`EFI_UNSUPPORTED`、`EFI_BAD_BUFFER_SIZE`、`EFI_BUFFER_TOO_SMALL`、`EFI_NOT_READY`、`EFI_DEVICE_ERROR`、`EFI_OUT_OF_RESOURCES`、`EFI_NOT_FOUND`。判断失败一律用 `failed()`；正数状态是警告，不算失败。代码里有几处专门比较 `EFI_BUFFER_TOO_SMALL`，那是“探测缓冲区大小”的正常返回，不能当错误提前退出。

### GUID

```rust
pub struct Guid { pub data1: u32, pub data2: u16, pub data3: u16, pub data4: [u8; 8] }
```

字段按 EFI_GUID 的内存布局存放，前三个字段在内存里是小端。常量包括：`LOADED_IMAGE_GUID`（查本镜像的设备和加载信息）、`SIMPLE_FILE_SYSTEM_GUID`（打开引导分区）、`FILE_INFO_GUID`（取文件大小）、`GRAPHICS_OUTPUT_GUID`（找 GOP）、`ACPI2_TABLE_GUID` / `ACPI1_TABLE_GUID`（RSDP）、`SMBIOS_TABLE_GUID`、`DTB_TABLE_GUID`、`RISCV_BOOT_GUID`。比较直接用 `==`，派生实现了 `PartialEq`。

### 内存类型

常量按 UEFI 编号排列：`EFI_RESERVED_MEMORY_TYPE`(0)、`EFI_LOADER_CODE`(1)、`EFI_LOADER_DATA`(2)、`EFI_BOOT_SERVICES_CODE`(3)、`EFI_BOOT_SERVICES_DATA`(4)、`EFI_RUNTIME_SERVICES_CODE`(5)、`EFI_RUNTIME_SERVICES_DATA`(6)、`EFI_CONVENTIONAL_MEMORY`(7)、`EFI_UNUSABLE_MEMORY`(8)、`EFI_ACPI_RECLAIM_MEMORY`(9)、`EFI_ACPI_MEMORY_NVS`(10)、`EFI_MEMORY_MAPPED_IO`(11)、`EFI_PERSISTENT_MEMORY`(14)。

分配类型 `ALLOCATE_ANY_PAGES` / `ALLOCATE_MAX_ADDRESS` / `ALLOCATE_ADDRESS` 分别对应 `AllocateAnyPages` / `AllocateMaxAddress` / `AllocateAddress`。`RESET_COLD` 给 `ResetSystem` 用。内存描述符 `EfiMemoryDescriptor` 是 40 字节：`kind`、`pad`、物理/虚拟起始、页数、属性。

## console：ConOut 文本控制台

控制台不画 GOP、不带字库，字符全部交给固件的 `OutputString`，字形和滚动由固件负责。模块内保存 ConOut 指针、行列数（默认 80×25）和当前文本属性。

### init / clear / columns / rows

```rust
pub fn init(st: *mut EfiSystemTable)
pub fn clear()
pub fn columns() -> i32
pub fn rows() -> i32
```

`init` 从系统表取 `con_out`，依次 `Reset`、设浅灰属性、开光标、用 `QueryMode` 查当前模式的行列（查不到就保留 80×25）、清屏并归位。`st` 为空或 `con_out` 为空时静默返回，之后所有输出变成空操作，这是启动早期最容易被忽略的失败方式。`clear` 清屏、重新应用保存的属性、把光标移回左上角；`columns`/`rows` 返回缓存值，`init` 之前就是 80/25。

### set_color / set_cursor

```rust
pub fn set_color(attr: u8)
pub fn set_cursor(x: i32, y: i32)
```

`attr` 是 UEFI 文本属性字节：低 4 位前景色（`EFI_BLACK`..`EFI_WHITE`），第 4–6 位背景色。`set_color` 会记住这个值，之后的 `clear` 用它恢复背景。`set_cursor` 会把坐标夹到 `[0, cols-1] × [0, rows-1]`，负数按 0 处理，所以不会因为越界让固件返回错误。

### puts / putc / Writer

```rust
pub fn puts(s: &str)
pub fn putc(c: char)
pub struct Writer;
```

`puts` 逐字符转 UTF-16：`\n` 换成 CRLF（固件不自动回车），`\r` 和 `\b` 原样送，超过 `0xFFFF` 的字符变成 `?`。内部用 128 个 `Char16` 的栈缓冲攒满再发，长行会被拆成多次 `OutputString`，不影响显示。`putc` 只是把字符编码成 UTF-8 再走 `puts`。`Writer` 实现 `core::fmt::Write`，`kprint!` 就是靠它把格式化结果接到 ConOut。

### 后端分发

```rust
pub const BACKEND_EFI: u8 = 1;
pub const BACKEND_FB: u8 = 0;
pub fn set_backend(b: u8)
pub fn backend() -> u8
pub fn on_fb() -> bool
```

这一层不再只面向 ConOut。`set_backend(BACKEND_FB)` 之后，`puts`/`clear`/
`set_color`/`set_cursor`/`columns`/`rows` 全部转给 `term`（自己画帧缓冲），
ConOut 指针仍在，只是不再用。设计成同一个入口分发，是为了让 `menu.rs`、
`kprint!`、panic 处理一行都不用改；反过来，只要有一条路径没分发到，屏幕上
就会出现"一半字、一半空"的怪现象。

`set_backend` 是单向开关，不负责重新初始化：切到 FB 之前 `term::init` 必须
已经成功，否则 `columns()` 返回 1、`clear()` 什么都不做。`lib.rs` 先
`term::init` 成功才切换，`proto::apply_display` 在 `console = efi` 时切回去。

## memory：内存图、池分配、页分配

### MemMap 与描述符读取

```rust
pub struct MemMap { pub map: *mut u8, pub size: usize, pub desc_size: usize,
                    pub key: usize, pub version: u32 }
pub fn count(&self) -> usize
pub fn descriptor(&self, index: usize) -> Option<EfiMemoryDescriptor>
pub fn iter(&self) -> MemMapIter<'_>
```

`size` 是固件实际写入的字节数，`desc_size` 是单个描述符的步长，通常大于 `size_of::<EfiMemoryDescriptor>()`。`count()` 用 `size / desc_size`，不能拿 `size / 40` 算。`descriptor` 按 `index * desc_size` 定位，用 `read_unaligned` 读取：UEFI 只保证描述符 4 字节对齐，直接解引用 8 字节对齐的 `EfiMemoryDescriptor` 是未定义行为，x86 上可能侥幸能跑，别的平台不一定。越界返回 `None`。`iter` 只是对 `descriptor` 的包装，产出的是描述符副本。

`MemMap` 派生了 `Copy`，误拷贝会导致同一块池内存被释放两次；需要转移所有权时用 `map_free` 清空原值，或者显式只保留一份。

### map_get / map_free

```rust
pub fn map_get() -> Option<MemMap>
pub fn map_free(mm: &mut MemMap)
```

`map_get` 先用空缓冲区探测所需大小，期望拿到 `EFI_BUFFER_TOO_SMALL`；然后按 `size + desc_size * 8` 多留一点余量分配池内存，因为分配动作本身会新增描述符；再取一次。最多重试 8 次，每次失败都释放缓冲区。没有 Boot Services 或探测返回非 `BUFFER_TOO_SMALL` 时返回 `None`。返回的 `key` 与这次内存图对应，`ExitBootServices` 必须用同一个 key。`map_free` 释放缓冲区并把结构重置为空，对空指针安全。

### alloc_pool / free_pool

```rust
pub fn alloc_pool(size: usize) -> Option<*mut u8>
pub fn free_pool(p: *mut u8)
```

`alloc_pool` 用 `EFI_LOADER_DATA` 调 `AllocatePool`，失败返回 `None`。池内存不清零，别假设拿到的是 0。`free_pool` 对空指针直接返回。`boot_services()` 只判断指针是否为空，退出 Boot Services 之后指针仍然非空，所以退出后调用 `free_pool` 不会“自动跳过”，而是真的跳进已失效的固件函数。

### alloc_pages 系列与 zero

```rust
pub fn alloc_pages(pages: u64) -> Option<u64>
pub fn alloc_pages_at(addr: u64, pages: u64) -> Option<u64>
pub fn alloc_pages_below(max_addr: u64, pages: u64) -> Option<u64>
pub fn zero(addr: u64, bytes: u64)
```

三个函数都以 `EFI_LOADER_DATA` 分配，单位是 4096 字节的页，返回物理基地址。`alloc_pages` 不限制地址；`alloc_pages_at` 要求固件在指定地址分配，地址必须页对齐且整段空闲，否则返回 `None`，它不会退而求其次换地址；`alloc_pages_below` 只保证结果不高于 `max_addr`，不要假设返回地址等于 `max_addr - pages*4096`。三者都不清零，需要零页就自己调 `zero`。`zero` 直接 `write_bytes` 到物理地址；启动阶段恒等映射还在，物理地址可以直接当指针用。传 0 地址或 0 长度时直接返回，但调用方仍要保证区间确实已分配。

### exit_boot_services

```rust
pub fn exit_boot_services()
```

固件要求传入的 `MapKey` 与当前内存图一致，而取图之后任何分配都会让 key 失效，所以这里循环最多 32 次：每次重新 `map_get`，用新 key 调 `ExitBootServices`，失败就释放内存图再试。成功后直接返回，故意不释放那份内存图——此时 `FreePool` 已经不可用，这份泄漏是有意的。32 次都失败、取不到内存图或没有 Boot Services 时走 `fatal!`。

返回之后能用的东西只剩三样：已经分配好的内存、已经建好的页表、Runtime Services（重启等）。池分配、页分配、文件、协议查找、ConOut 全部失效；这行代码之后不要再 `kprint!`。调用前必须把所有要交给内核的数据准备完。

## Runtime Services：目前只用 GetVariable

`EfiRuntimeServices` 的槽位按规范顺序排列，但除 `reset_system` 之外全部声明成 `*mut c_void`，只有一个例外：

```rust
pub type EfiGetVariable = unsafe extern "efiapi" fn(
    *mut Char16, *mut Guid, *mut u32, *mut usize, *mut c_void,
) -> EfiStatus;
```

`secureboot.rs` 要用它读 `SecureBoot` 和 `SetupMode`，所以给了真实签名；其余槽位没有人调用，保留裸指针可以少写一批签名，也不会因为写错参数类型而悄悄跳错地址。`GetVariable` 的用法是：变量名传 NUL 结尾的 UTF-16，`VendorGuid` 传 `EFI_GLOBAL_VARIABLE`，`Attributes` 可以给 NULL，`DataSize` 传入缓冲区大小、返回实际大小；返回非负状态即成功。变量不存在通常返回 `EFI_NOT_FOUND`，按"没有这个变量"处理，不要当致命错误。

## fs：从引导分区读文件

### init 与路径规则

```rust
pub fn init() -> bool
```

`init` 通过本镜像的 `LoadedImage` 拿到 `device_handle`，再找 `SimpleFileSystem`，最后 `OpenVolume` 得到根目录句柄并缓存。任何一步失败返回 `false`，根目录保持为空，之后所有读取都返回 `None`。`lib.rs` 忽略了这个返回值。

内部路径转换把开头的 `/` 或 `\` 视为根，没有前缀就自动补 `\`，并把 `/` 全部换成 `\`。转换是逐字节的，非 ASCII 的 UTF-8 字节会被当成单个 Latin-1 字符，中文路径基本打不开。总长上限 511 个 UTF-16 单元，超出返回失败。

### size / load

```rust
pub fn size(path: &str) -> Option<u64>
pub fn load(path: &str, dst: *mut u8, max: usize) -> Option<u64>
```

`size` 先 `GetInfo` 探测 `EFI_FILE_INFO` 所需大小，分配池内存后再取一次，返回 `file_size`，最后释放缓冲并关闭文件。任何一步状态不对都返回 `None`。池分配失败时函数会提前返回而没有关闭文件句柄，这是当前实现的疏漏，频繁失败会积累句柄。

`load` 把文件读进调用方给的缓冲区，最多 `max` 字节，返回实际字节数。缓冲区刚好填满时，它会再试探读 1 字节来区分“正好读完”和“文件更大”：读到数据就返回 `None`，避免静默截断。它不分配内存、不补 NUL，`dst` 必须至少有 `max` 字节可写。

### Blob 与 load_alloc

```rust
pub struct Blob { pub ptr: *mut u8, pub len: u64 }
pub fn as_slice(&self) -> &[u8]
pub fn load_alloc(path: &str) -> Option<Blob>
```

`load_alloc` 先取大小，多分配 1 字节，读满后校验字节数一致，再在末尾写 0，方便当 C 字符串用；`len` 不包含这个 0。`as_slice` 在指针为空或长度为 0 时返回空切片，否则按 `len` 构造切片。`Blob` 实现了 `Drop`，析构时 `free_pool` 释放缓冲区。关键前提：`Blob` 必须在 `exit_boot_services` 之前析构，退出之后 `FreePool` 不可用，任何延迟释放都会调进已经失效的固件函数。

### Reader：按偏移随机读

```rust
pub struct Reader { file: *mut EfiFileProtocol, size: u64 }
pub fn open(path: &str) -> Option<Reader>
pub fn size(&self) -> u64
pub fn read_at(&self, off: u64, buf: &mut [u8]) -> usize
```

`load` 那套是"整个文件读进来"，字体用不了：NotoSansCJK 一个 TTC 有 19 MB，
而解析时一次只需要几十字节（`head`、`hmtx` 的一项、某个 charstring）。`Reader`
保持文件句柄打开，用 `SetPosition` + `Read` 定位读取，`read_at` 返回实际读到
的字节数（越界就是短读）。它实现了 `font::Source`，所以 `Face::open`、
`cff::Cff::parse` 这些都不必关心数据是文件还是内存。

`Drop` 里关闭句柄，所以 `Reader` 必须在句柄还有效的范围内存活——`term` 把它
放在一个 `SyncCell<Option<Reader>>` 静态里，整个引导过程一直持有。

## wc：把帧缓冲改成 write-combining

```rust
pub fn set_write_combining(base: u64, len: u64) -> Result<(), EfiStatus>
pub fn enabled() -> bool
```

通过 `gEfiCpuArchProtocolGuid` 的 `SetMemoryAttributes` 把 `[base, base+len)`
设成 `EFI_MEMORY_WC`。属性按 4 KiB 页生效，两端向外对齐，否则最后一行像素
可能落在范围外。失败返回 `Err`，调用方保持 UC 继续跑——功能不受影响，只是
慢；结果记在 `enabled()` 里供 `Display:` 那行打印。细节见 `docs/term.md`。

## image：LoadImage / StartImage

`fs` 只能读文件，不能执行文件。要把控制权交给另一个 `.EFI`，得走 `LoadImage`，而它要的是**设备路径**：

```
PciRoot(0x0)/Pci(0x3,0x0)                               ← 本卷（ESP）的 DevicePath
+ 04 04 <len> \EFI\Microsoft\Boot\bootmgfw.efi \0      ← Media/FilePath 节点
+ 7f ff 04 00                                          ← End 节点
```

`build_path` 做的事就是：取 `fs::device_handle` 的 DevicePath，`base_len` 走到 End 节点（走不动就返回 `EFI_DEVICE_ERROR`，绝不按算出来的长度去 copy 固件给的数据），切掉 End，接一个 FilePath 节点，再补回 End。节点长度是 `4 + (字符数 + 1) * 2`，路径里的 `/` 一律换成 `\`，没有前导分隔符就补一个。

**End 节点的长度字段是 4，小端写作 `04 00`。**写成 `04 04` 就成了 1028，整条路径非法，固件的 `IsDevicePathValid` 不过，`GetFileBufferByFilePath` 返回 NULL，`LoadImage` 一律回 `EFI_NOT_FOUND`——不带任何解释。这个错字曾经害得我们以为"固件不支持按路径加载"，白绕了一大圈。

加载有两条路：

| 路线 | 谁开文件 | 拿到什么 | 用在哪 |
| --- | --- | --- | --- |
| `load_by_path` | 固件 | `DeviceHandle`/`FilePath` 都由固件填好，最完整 | 首选 |
| `load_from_memory` | 我们自己（`fs::load`） | 只传 `SourceBuffer` + 设备路径 | 上一条回 `EFI_NOT_FOUND` 时的兜底 |

兜底是给"路径解析不了"的固件留的后路：自己读文件这条路不依赖固件的文件系统栈，设备路径照样传进去，被加载的镜像仍拿得到 `DeviceHandle`——Windows Boot Manager 靠它找自己的 ESP。日志里会打一行 `LoadImage(...) by path failed: 0x...`，看到它说明走了兜底；正常情况下不该出现，`tests/chainload.sh` 专门盯着这一行（`check_absent`），因为路径拼错只会安静地退到兜底，功能上完全看不出来。

`BOOT_POLICY` 传 `FALSE`：我们是应用在加载镜像，不是在处理启动项。

`start` 就是 `StartImage`，返回的是被加载镜像自己的退出状态。`EFI_SUCCESS` 表示它正常退出并回到我们这里（Windows 一般不会），失败则把这个状态原样往上传，最后由 `efi_main` 还给固件。

## gop：查询 framebuffer 元数据

### Fb 与 init

```rust
pub struct Fb {
    pub valid: bool, pub address: u64, pub width: u32, pub height: u32, pub pitch: u32,
    pub bpp: u16, pub model: u8, pub red_size: u8, pub red_shift: u8,
    pub green_size: u8, pub green_shift: u8, pub blue_size: u8, pub blue_shift: u8,
    pub size: u64,
    pub host_memory: bool,
}
pub fn init() -> bool
pub fn adopt(fb: Fb)
pub fn fb() -> Fb
```

`init` 用 `LocateProtocol` 找第一个 GOP，读当前 `Mode` 和 `Mode->Info`，把地址、分辨率、每行字节数、像素格式记进全局 `Fb`。`pitch` 由 `pixels_per_scan_line * 4` 得到，`bpp` 固定写 32；只处理 32 位像素格式，格式是 `PIXEL_BLT_ONLY` 或未知值时返回 `false`，未知值还会打印一行。失败时 `FB` 保持无效状态，`fb()` 返回全零，内核侧靠 `valid`/`address` 判断有没有显示。

`host_memory` 标记这块"显存"是不是客户机普通内存：GOP 给的显存是设备 MMIO（UC），virtio-gpu 的显存是 `alloc_pages` 出来的普通内存（WB）。`efi_main` 只对 `!host_memory` 的帧缓冲做 WC 改造，`Display:` 行按它报 `wb`。`adopt` 是给自带 virtio-gpu 驱动用的：它自己构造好一份 `Fb` 交给全局，之后的绘制/清屏/`fill_fb` 对两条来源一视同仁。

### 像素格式

`PIXEL_RED_GREEN_BLUE_RESERVED_8BIT` 映射为 `model=0`，红 0/绿 8/蓝 16；`PIXEL_BLUE_GREEN_RED_RESERVED_8BIT` 是 `model=1`，蓝 0/绿 8/红 16；`PIXEL_BIT_MASK` 是 `model=2`，从 `pixel_information` 的三个掩码里算 shift（尾随零个数）和 size（置位个数）。掩码不连续时 size 会把所有置位都算进去，这是异常固件才会遇到的情况。`fill_fb` 在 `proto/mod.rs` 里把 `Fb` 逐字段抄进 `pb_framebuffer`，所以 `memory_model` 为 0/1 时掩码字段也照样有效，内核可以统一按掩码解码。

## pci：EFI_PCI_IO_PROTOCOL 的配置空间访问

```rust
pub struct Config { /* bus/dev/func + EFI_PCI_IO_PROTOCOL* */ }
impl Config {
    pub fn find(vendor: u16, device: u16) -> Option<Config>
    pub fn read8/16/32(&self, reg: u8) -> Option<u8/u16/u32>
    pub fn write16/32(&self, reg: u8, value: u16/u32) -> bool
    pub fn bar(&self, index: u8) -> Option<(u64, bool, bool)>
    pub fn enable_bus_master(&self)
    pub fn detach_driver(&self) -> bool
    pub fn bdf(&self) -> (usize, usize, usize)
    pub fn segment(&self) -> usize
    pub fn vendor(&self) -> u16
    pub fn device(&self) -> u16
}
```

读配置空间有两种协议可选：`EFI_PCI_ROOT_BRIDGE_IO_PROTOCOL` 按
`(bus<<24)|(dev<<16)|(func<<8)|reg` 寻址整条总线，`EFI_PCI_IO_PROTOCOL`
则由固件把每个设备的句柄准备好，按寄存器号直接读写。这里选后者：枚举
`LocateHandleBuffer(ByProtocol)` 拿到的句柄列表，对每个句柄 `GetLocation`
取 bus/dev/func，`find` 按厂商/设备号匹配。少一层根桥→总线的映射假设，
多根桥、多 PCIe 栈的机器上不容易错。

两个值得记的坑：

* **`Mem`/`Io`/`Pci` 是二指针结构，不是函数指针。**
  `EFI_PCI_ROOT_BRIDGE_IO_PROTOCOL` 里这三项是 `PCI_ACCESS`（Read+Write
  两个指针），所以 `Pci.Read` 在偏移 56 而不是 40——按后者取就会调到
  `Io.Read`，读配置空间读回垃圾。选 `EFI_PCI_IO_PROTOCOL` 顺便绕开了这个
  布局雷区，但任何 `repr(C)` 协议结构都得对着 EDK2 头文件逐字段核对。
* **detach 必须在 reset 之前。** OVMF 自己的 virtio-gpu 驱动占着设备，
  我们一复位它就撞进 `CpuDeadLoop`，机器假死。`detach_driver` 先
  `LocateHandleBuffer` 找到同一 BDF 的 `EFI_PCI_IO_PROTOCOL` 句柄，再
  `DisconnectController` 把固件驱动请下来；断开不干净时宁可放弃接管。

`enable_bus_master` 要在 **detach 之后**调：驱动的 `Stop()` 会把命令寄存器
里的 memory/bus-master 位清掉，顺序反了 BAR 读回来全是 0。

## virtio：自带的 virtio-gpu 驱动

```rust
pub fn init() -> Option<gop::Fb>      // 接管成功返回可绘制的帧缓冲
pub fn present()                      // 把脏区逐块 transfer + flush 给设备
pub fn mark_dirty()                   // 标记整屏都变了
pub fn mark_dirty_rect(x, y, w, h)    // 只标记一块矩形
pub fn active() -> bool
```

virtio-gpu 不提供 GOP 帧缓冲——固件在这种设备上压根没有显示输出。而
终端需要一块能写的显存，所以自己驱动它。现代（virtio 1.0）PCI 设备的
MMIO 区域靠 PCI capability 链表定位（`cfg_type`：1=common、2=notify、
4=device），`scan_caps` 只认这三个，BAR 必须是 memory（IO BAR 直接跳过）。

初始化序列（每步失败都留一句话在串口上）：

1. `find` 在 `EFI_PCI_IO_PROTOCOL` 句柄里按 `1af4:1050` 找设备（`1010`
   是 legacy 接口，只打提示不支持）；
2. `detach_driver` + `enable_bus_master`（顺序见 pci 一节）；
3. 写 0 复位设备，`negotiate` 认 `VIRTIO_F_VERSION_1`；
4. `setup_queue`：一个 split ring（8 个描述符），desc/avail/used 从同一页
   切出来，基地址按 64 位写进 common cfg；
5. `GET_DISPLAY_INFO` 挑一个启用的 scanout（没有就按 1024x768 无头启动）；
6. `alloc_pages` 一块背板当显存 → `RESOURCE_CREATE_2D`（B8G8R8X8，和
   GOP 的 `PixelBlueGreenRedReserved8BitPerColor` 同号）→
   `RESOURCE_ATTACH_BACKING` → `SET_SCANOUT`。

关键认知：**virtio-gpu 的显存是客户机自己的 RAM**。像素写到 `alloc_pages`
的普通内存里，设备并不自动感知，所以每次画完要 `TRANSFER_TO_HOST_2D`
把脏区搬给设备、`RESOURCE_FLUSH` 通知 scanout 刷新。`term.rs`/`gfx.rs`
的绘制原语按实际画过的矩形调 `mark_dirty_rect`，`puts`/`clear` 结束时调
`display::present`。这块内存本来就是 WB，不做 WC 改造。

脏区缓冲是定长的 8 块小表：新矩形与已有块相交或紧挨着就并成一块（逐像素
的字形混合正是靠这一步收拢，否则几行字就把表撑碎）；表满了退化成整屏一次
提交，宁可多传也不漏传。`present` 只对表里的每块各发一条 transfer + flush，
倒计时那种只改状态条的局部重画就只搬那一条，不再整屏 memcpy。

排查时踩过的坑：`RESOURCE_CREATE_2D` 的命令号是 **0x0101**——凭直觉写成
0x0102 结果那是 `RESOURCE_UNREF`，设备一直回"资源不存在"，从串口的
`rejected` 一行才看出来。virtqueue 轮询时要用 `used.idx` 与本地
`last_used` 的差值逐个对账（设备可能一次完成多个请求），不能只看
`id == 0`。

## display：显示后端选择

```rust
pub fn init(mode: u8) -> bool      // mode 取 config::PB_GPU_*
pub fn name() -> &'static str      // "virtio-gpu (self-hosted)" / "GOP"
pub fn present() / mark_dirty() / mark_dirty_rect(x, y, w, h)
```

按 `boot.cfg` 的 `gpu` 键分发：`virtio` 只走自带驱动（失败退 GOP），
`gop` 只走 GOP，`auto` 先 GOP 后 virtio-gpu。选择结果记在
`Display:` 那行里（`name()`），上层只需要 `present`/`mark_dirty(_rect)`
这组转发。GOP 直接写显存，脏区标记在它这里是空操作。

## tables：RSDP / SMBIOS / DTB

```rust
pub fn init()
pub fn rsdp() -> u64
pub fn smbios() -> u64
pub fn dtb() -> u64
```

`init` 遍历系统表的 `configuration_table`，按 GUID 取第一个匹配项：`ACPI2_TABLE_GUID` 或 `ACPI1_TABLE_GUID` 记为 RSDP（哪个先出现用哪个，不优先 XSDT），`SMBIOS_TABLE_GUID` 记为 SMBIOS，`DTB_TABLE_GUID` 记为 DTB。找到后打印一行地址。三个 getter 返回物理地址，没找到就是 0。这层不做签名校验、不解析 RSDP 指向的 XSDT、也不检查 DTB 魔数，拿到的就是固件给的指针。RISC-V 的 `rng_init` 会直接读 DTB 里的 ISA 字符串，所以 `init` 必须在 `arch::init` 之前跑。
