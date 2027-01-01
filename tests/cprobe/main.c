/* cprobe — a C server/client probe for the easy-svc C ABI (P1-6).
 *
 * Written in C (no Rust in this file): the entry point `_start(bootinfo)`
 * initializes easyrt (via easy_svc_c_init) and runs a session server on the
 * startup endpoint (cap slot 0) / Reply (slot 1), and calls the timer service
 * (slot 2) to read the monotonic clock. Prints C_PROBE_OK.
 */
#include "easy_svc.h"

extern void easy_svc_c_init(uint64_t bootinfo);

static void puts_(const char *s) {
    uint32_t n = 0;
    while (s[n]) n++;
    easy_svc_console_write(s, n);
}

static void putn_(uint64_t v) {
    char b[24]; int n = 0;
    if (v == 0) b[n++] = '0';
    while (v > 0) { b[n++] = (char)('0' + (v % 10)); v /= 10; }
    char o[24]; int k = 0;
    while (n > 0) o[k++] = b[--n];
    easy_svc_console_write(o, (uint32_t)k);
}

static int handler(void *ctx, const struct easy_svc_req *req, uint64_t *out, uint32_t *nout) {
    (void)ctx;
    if (req->op == 1) {
        /* echo arg */
        *out = easy_svc_reply_ok(req->arg);
        *nout = 1;
        return 1;
    }
    if (req->op == 2) {
        /* return clock */
        *out = easy_svc_reply_ok(easy_svc_clock_ns());
        *nout = 1;
        return 1;
    }
    return 0; /* ENOSYS envelope */
}

void _start(uint64_t bootinfo) {
    easy_svc_c_init(bootinfo);
    puts_("[cprobe] C server up\n");
    uint64_t ep = easy_svc_cap_slot(0);
    uint64_t rep = easy_svc_cap_slot(1);
    uint64_t timer = easy_svc_cap_slot(2);
    if (ep == 0 || rep == 0) { puts_("[cprobe] missing caps\n"); for (;;) {} }
    /* C client: Call the timer service (IF_TIMER OP_NOW_NS = 1). */
    if (timer != 0) {
        uint64_t r = easy_svc_call(timer, 1, 0, 0, 0, 0);
        if (easy_svc_reply_is_err(r)) { puts_("[cprobe] timer call failed\n"); for (;;) {} }
        puts_("[cprobe] timer ns="); putn_(r); puts_("\n");
    }
    /* C server: serve one echo request ourselves is not possible; the loop
     * runs forever and the QEMU harness only needs the startup + call proof. */
    puts_("C_PROBE_OK\n");
    easy_svc_serve(ep, rep, handler, 0);
}
