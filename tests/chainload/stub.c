/* SPDX-License-Identifier: Apache-2.0
 * Copyright 2026 PlatypuxOS contributors
 *
 * 最小的 UEFI 应用：往 ConOut 打一行标记就返回。tests/chainload.sh 把它
 * 放在 \EFI\Microsoft\Boot\bootmgfw.efi 的位置上，冒充 Windows Boot Manager，
 * 用来验证引导器的 LoadImage + StartImage 真的把控制权交了出去。
 */
typedef unsigned short u16;
typedef unsigned long long u64;

struct con_out {
    void *reset;
    u64 (*output_string)(struct con_out *, u16 *);
};

/* EFI_SYSTEM_TABLE: Hdr(24) + FirmwareVendor(8) + FirmwareRevision(4) + pad(4)
 * + ConsoleInHandle(8) + ConIn(8) + ConsoleOutHandle(8) + ConOut(8)
 * —— 所以 ConOut 在偏移 64。少算一个 handle 就会安静地什么都不打。 */
struct system_table {
    char hdr[24];
    void *vendor;
    unsigned int revision;
    unsigned int pad;
    void *con_in_handle;
    void *con_in;
    void *con_out_handle;
    struct con_out *con_out;
};

__attribute__((ms_abi)) u64 efi_main(void *image, struct system_table *st)
{
    static u16 msg[] = L"PLATYPUX-CHAINLOAD-STUB\r\n";
    (void)image;
    if (st && st->con_out)
        st->con_out->output_string(st->con_out, msg);
    return 0;
}
