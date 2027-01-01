/* easy_svc.h — C ABI header for the easyos service framework (P1-6).
 *
 * A C server (or client) on easyos links against a small Rust static library
 * (`libeasy_svc_c.a`, crate `easy-svc-c`) that exposes the easy-svc session
 * protocol with a C ABI:
 *
 *   server:  easy_svc_serve(ep_slot, reply_slot, handler, ctx)
 *            -> calls handler(op, arg, words, nwords, out, *nout) per request
 *               and replies with the one-word envelope.
 *   client:  easy_svc_call(ep_slot, op, words, nwords, caps, ncaps) -> reply
 *
 * Build (x86_64-unknown-none):
 *   cargo build --release --offline -p easy-svc-c --target x86_64-unknown-none
 *   clang --target=x86_64-unknown-none -nostdlib -static -fno-pic \
 *         -T linker.ld -o myserver.elf main.c libeasy_svc_c.a
 *
 * The header is also usable from host unit tests (base-linux easyrt).
 */
#ifndef EASY_SVC_H
#define EASY_SVC_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* One request handed to a C server handler. */
struct easy_svc_req {
    uint32_t op;        /* label of the request */
    uint32_t arg;       /* words[0] low 32 bits */
    uint64_t badge;     /* sender badge */
    const uint64_t *words; /* MR0.. (at most 16) */
    uint32_t nwords;
    uint64_t cap0;      /* capability installed in the receive slot, or 0 */
};

/* Server handler: fill out[0] (the reply word) and return 1, or return 0 to
 * reply with an ENOSYS error envelope (bit 63 set | errno). */
typedef int (*easy_svc_handler)(void *ctx, const struct easy_svc_req *req,
                                uint64_t *out, uint32_t *nout);

/* Run the session loop on the startup caps `ep_slot` (own endpoint) and
 * `reply_slot` (own Reply object). Never returns. */
void easy_svc_serve(uint64_t ep_slot, uint64_t reply_slot,
                    easy_svc_handler handler, void *ctx);

/* Send one request and wait for the one-word reply envelope. Returns the
 * reply word (bit 63 = error, low 32 bits = errno). */
uint64_t easy_svc_call(uint64_t ep_slot, uint32_t op,
                       const uint64_t *words, uint32_t nwords,
                       const uint64_t *caps, uint32_t ncaps);

/* Startup page helpers (cap slots granted by init). */
uint64_t easy_svc_cap_slot(uint32_t index);
uint32_t easy_svc_startup_argc(void);
uint32_t easy_svc_startup_argv(uint32_t index, char *dst, uint32_t max);
uint32_t easy_svc_startup_env(uint32_t index, char *dst, uint32_t max);

/* Console + clock. */
void easy_svc_console_write(const char *s, uint32_t len);
uint64_t easy_svc_clock_ns(void);

/* Reply envelope helpers (match easy_svc::session::Reply). */
static inline uint64_t easy_svc_reply_ok(uint64_t v) { return v & ~(1ULL << 63); }
static inline uint64_t easy_svc_reply_err(uint32_t e) { return (1ULL << 63) | (uint64_t)e; }
static inline int easy_svc_reply_is_err(uint64_t w) { return (int)(w >> 63); }

#ifdef __cplusplus
}
#endif

#endif /* EASY_SVC_H */
