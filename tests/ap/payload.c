/* SPDX-License-Identifier: Apache-2.0 */
/* Copyright 2026 PlatypuxOS contributors */
typedef unsigned long u64;
typedef unsigned int u32;
typedef unsigned short u16;
typedef unsigned char u8;

#define PB_REQUEST_MAGIC 0xc4e9a1357b20df68ULL
#define PB_REQUESTS_START_MAGIC 0x9d6f4a2c17b85e30ULL
#define PB_REQUESTS_END_MAGIC 0x35c8f01a96d24be7ULL
#define PB_REQUEST_AP_START 16

struct pb_request {
    u64 magic;
    u32 type;
    u32 size;
    u64 revision;
    void *response;
};

struct pb_ap_start_request {
    struct pb_request request;
    u64 entry;
    u64 arg;
    u64 stack_size;
    u64 flags;
};

struct pb_ap_start_response {
    u64 cpus;
    u64 started;
    u64 failed;
    u64 bsp_cpu_index;
};

#if defined(__x86_64__)
static inline void outb(u16 port, u8 value)
{
    __asm__ volatile("outb %0, %1" : : "a"(value), "Nd"(port));
}

static inline u8 inb(u16 port)
{
    u8 value;
    __asm__ volatile("inb %1, %0" : "=a"(value) : "Nd"(port));
    return value;
}

static void putc(char c)
{
    while ((inb(0x3FD) & 0x20) == 0)
        ;
    outb(0x3F8, (u8)c);
    if (c == '\n') {
        while ((inb(0x3FD) & 0x20) == 0)
            ;
        outb(0x3F8, '\r');
    }
}

static void halt_forever(void)
{
    for (;;)
        __asm__ volatile("cli; hlt");
}
#else
static void putc(char c)
{
    volatile unsigned char *uart = (volatile unsigned char *)0x10000000UL;

    while ((uart[5] & 0x20) == 0)
        ;
    uart[0] = (unsigned char)c;
}

static void halt_forever(void)
{
    for (;;)
        __asm__ volatile("wfi");
}
#endif

static void puts_(const char *s)
{
    while (*s)
        putc(*s++);
}

static void puthex(u64 v)
{
    char buf[16];
    int n = 0;

    if (v == 0) {
        putc('0');
        return;
    }
    while (v != 0) {
        u32 d = (u32)(v & 15);
        buf[n++] = (char)(d < 10 ? '0' + d : 'a' + d - 10);
        v >>= 4;
    }
    while (n != 0)
        putc(buf[--n]);
}

static void putdec(u64 v)
{
    char buf[20];
    int n = 0;

    if (v == 0) {
        putc('0');
        return;
    }
    while (v != 0) {
        buf[n++] = (char)('0' + (v % 10));
        v /= 10;
    }
    while (n != 0)
        putc(buf[--n]);
}

/* AP 是在 BSP 跳进内核之前就被拉起来的，跑 entry 的时候内核的 .bss、
   全局初始化都还不存在。所以入口第一件事就是原地等 BSP 放行。 */
static volatile u64 ap_gate;
static volatile u64 ap_turn = 1;

#if defined(__x86_64__)
void ap_entry(u64 cpu, u64 arg)
#else
void ap_entry(u64 hartid, u64 cpu, u64 arg)
#endif
{
#if defined(__x86_64__)
    u64 hartid = 0;
#endif
    while (ap_gate == 0)
        ;
    while (ap_turn != cpu)
        ;

    puts_("AP  cpu=");
    putdec(cpu);
    puts_(" hart=");
    putdec(hartid);
    puts_(" arg=");
    puthex(arg);
    puts_("\n");
    ap_turn = cpu + 1;

    for (;;)
        halt_forever();
}

__attribute__((section(".pb_requests_start"), used))
static const u64 pb_requests_start = PB_REQUESTS_START_MAGIC;

__attribute__((section(".pb_requests"), used, aligned(8)))
static struct pb_ap_start_request ap_request = {
    .request = {
        .magic = PB_REQUEST_MAGIC,
        .type = PB_REQUEST_AP_START,
        .size = sizeof(struct pb_ap_start_request),
        .revision = 0,
        .response = 0,
    },
    .entry = (u64)&ap_entry,
    .arg = 0x5a5a1234,
    .stack_size = 16384,
    .flags = 0,
};

__attribute__((section(".pb_requests_end"), used))
static const u64 pb_requests_end = PB_REQUESTS_END_MAGIC;

void kmain(void)
{
    struct pb_ap_start_response *resp;

    puts_("\nap-test: payload entered\n");

    resp = (struct pb_ap_start_response *)ap_request.request.response;
    if (resp == 0) {
        puts_("ap-test: no AP_START response\n");
    } else {
        puts_("ap-test: cpus=");
        putdec(resp->cpus);
        puts_(" started=");
        putdec(resp->started);
        puts_(" failed=");
        putdec(resp->failed);
        puts_(" bsp_cpu=");
        putdec(resp->bsp_cpu_index);
        puts_("\n");
    }

    puts_("ap-test: BSP spinning\n");
    /* 放行要放在 BSP 全部输出之后：AP 一旦开始打印，两边同时写串口
       会把这一行拆散。 */
    ap_gate = 1;

    for (;;)
        halt_forever();
}
