# reconfigured — easyos on-device runtime configuration evaluator

`reconfigured` reads `/etc/easyos/configuration.ncl` on the running device,
evaluates it with Nickel (`nickel-lang-core`), and applies the resulting
per-service overrides to `init` through `OP_APPLY_OVERRIDE` (env/argv/
priority/sc_budget/sc_period/restart policy; `OVR_RESTART` restarts the
service with the dependency cascade).

## Deployment (linuxserver route)

`reconfigured` is a **musl static Rust binary** (x86_64-unknown-linux-musl)
that runs as an ordinary Linux guest inside a **linuxserver** instance. It
does not need POSIX from coreland: the only bridge it uses is the
linuxserver's `/dev/easyos-reconfig` device, whose ioctl is implemented by
linuxserver (the single task holding `IF_INIT_CTL`):

| ioctl | argument (32 bytes) | meaning |
|---|---|---|
| 1 `READ_FILE` | `[path_ptr, path_len, out_ptr, out_cap]` | read a VFS file into guest memory → length |
| 2 `WRITE_FILE` | `[path_ptr, path_len, data_ptr, data_len]` | write/create a VFS file → length |
| 3 `INITCTL` | `[op, nwords, words_ptr, out_ptr]` | call `initctl` op with `nwords` words → 0; reply word at `out_ptr` |
| 4 `NOW_NS` | — | monotonic nanoseconds |
| 5 `INITCTL_WORDS` | `[op, nwords, words_ptr, out_ptr]` | multi-word initctl (up to 3 reply words at `out_ptr`) |

`configuration.ncl` is the same schema as `easy-manifests`' `SystemCfg`
(`{ generation, services: [ { name, priority, env, argv, restart, ... } ] }`).
Service indices are resolved by name through `OP_STAT` + `OP_SERVICE_NAME`.

## Build & smoke

```bash
# binary (musl static, ~12 MB)
cd tools/reconfigured
cargo build --release --target x86_64-unknown-linux-musl

# QEMU smoke: coreland base + linuxserver + reconfigured (prints timings)
bash tools/reconfigured/smoke.sh
```

Expected serial output:

```
[reconfigured] read=0.7ms eval=54ms services=1 gen=2
[init] apply_override svc=13 flags=1 prio=120
[init] restarting vmmd (restarts=1)
[init] restarted vmmd
[reconfigured] apply vmmd idx=13 ok at 15.5ms
[reconfigured] total=70ms
RECONFIGURED_OK
```

## Performance baseline (QEMU microvm, KVM, 1 vCPU, 3 GiB)

| phase | time |
|---|---|
| read `configuration.ncl` through the bridge (1 VFS read) | 0.7 ms |
| Nickel evaluation (`nickel-lang-core 0.19`, std-only, musl static) | **54–80 ms** |
| apply override + restart `vmmd` (initctl + cascade) | 15 ms |
| total end-to-end | **70–97 ms** |

The eval cost is dominated by Nickel's stdlib loading/typechecking of the
configuration (the same order as `easy-manifests` on a host); the bridge and
activation overhead are small (sub-ms per initctl call, restart is the
service's own boot time).
