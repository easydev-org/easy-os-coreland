# POSIX / Linux ABI → easyos 机制对照（P3-PLAN §10.1）

> 来源：`unixulator`（linuxserver，ring-3 Linux ABI server）的 `src/main.rs::do_syscall`、
> `easy-os-coreland` 的服务与协议、`easy-os-kernel` 的 seL4 ABI。
> 目的：把 linuxserver 已实现的 Linux syscall 逐项映射到 easyos 的 kernel/coreland 机制，
> 标出“已提供 / 需扩展 / 缺失”。2026-12-31 初版。

## 1. 机制基线（kernel seL4 ABI + coreland）

| 机制 | easyos 位置 | 说明 |
|---|---|---|
| 线程/调度 | kernel TCB + SchedContext（`tcb_configure`/`tcb_set_sched_params`/`tcb_resume`/`tcb_suspend`/`tcb_write_registers`） | 无 `fork` 内核原语；用户态构造新 TCB/VSpace/CNode（linuxserver 自己建） |
| 地址空间 | kernel VSpace/PageTable/Frame（`frame_map`/`page_table_map`/`unmap`） | 缺中间页表 -> `FailedLookup`（用户态建 PageTable） |
| IPC | kernel Endpoint/Reply/Notification（`call`/`recv`/`reply_*`/`nbsend`/`wait`） | 服务间 `easy-svc::session` 协议 |
| 时间 | kernel timer IRQ → coreland `timerd`（`IF_TIMER`，`now_ns`） | 无内核 `sleep` syscall；用户态轮询/Notification |
| 内存分配 | coreland `memd`（child untyped + 配额，`IF_MEMMGR`）；`easy-alloc` | linuxserver 用 Frame/大页映射 guest 内存 |
| 文件 | coreland `imagefsd`（只读 CUBEIMG1，`IF_FS_OPEN`）、`minixfsd`（可写 Minix v1）、`vfsd`（overlay）、`stored`（内容寻址 + A/B generation） | `FsSession` 协议 + Frame 数据面；无 POSIX fd（linuxserver 自己合成） |
| 网络 | coreland `netd`（smoltcp，`IF_NET_REQ`，per-badge policy）+ `virtio-netd` | 无内核 socket；TCP/UDP 在 netd |
| 显示 | coreland `displayd`（`IF_DISPLAY_MGR`，arena Frame，`OP_GET_FRAME` 权限已收紧）+ `virtio-gpud` | linuxserver 合成 `/dev/fb0`（zone SharedPage） |
| 输入 | coreland `virtio-inputd` + `displayd`/`easy-svc` 输入事件 | evdev 合成在 linuxserver |
| 设备/IRQ | `platformd`（`IF_PLATFORM`：ECAM/ACPI/IOMMU 域/IRQ issue）+ `virtio-*` | DMA 域 `OP_DOMAIN_*`；中断经 IRQHandler/Notification |
| 随机 | `virtio-rngd`（`IF_RNG`） | `/dev/urandom` 数据源 |

## 2. syscall 对照（linuxserver `do_syscall` 已实现的调用面）

图例：**✅ 已提供**（机制齐、有回归）；**🟡 需扩展**（机制有缺口/仅部分）；**❌ 缺失**。

| 类别 | syscall | easyos 机制 | 状态 / 缺口 |
|---|---|---|---|
| 文件读 | `read(0)` `pread64(17)` `readv(19)` `getdents64(217)` | `imagefsd`/`vfsd`/`minixfsd` FsSession + `memd` | ✅ `FsClient` 2 MiB 大帧读（`vfsprobe`/`capcheck`）；linuxserver 在用户态做 fd/偏移 |
| 文件写 | `write(1)` `pwrite64(18)` `writev(20)` `truncate(76)` `ftruncate(77)` `fsync(74/75/162/306)` | `minixfsd` 可写 + overlay（`vfsd`）；`stored` PUT；`easy-svc::fs::persist` + `OP_SYNC_OVERLAY`/`OP_RESTORE_OVERLAY`（`vfsd::Overlay::sync_to_lower`/`restore_from_lower`） | ✅ overlay 可持久化到可写 lower（`CUBELAYER1` 落盘 + 重启回放，host 测试覆盖）；`minixfsd` 仍 v1（无 ext4） |
| 打开/元数据 | `open/openat/openat2(2/257/437)` `close(3)` `stat/fstat/lstat/newfstatat(4/5/6/262)` `statx(332)` `access/faccessat(21/269/439)` `lseek(8)` `getcwd(79)` `chdir/fchdir(80/81)` | FsSession（`OP_OPEN_SESSION/OP_STAT/OP_SET_ROOT`） | ✅ 文件元数据/路径在 linuxserver；`OP_CHMOD` 已有（minixfsd） |
| 目录/链接 | `mkdir/mkdirat(83/258)` `rmdir(84)` `unlink/unlinkat(87/263)` `rename(82)` `link(86)` `symlink(88)` `readlink/readlinkat(89/267)` | `minixfsd`（mkdir/unlink/rename/symlink）；`vfsd` overlay | ✅ 常规；`link` 硬链接需确认 minixfsd 实现 |
| 内存 | `mmap(9)` `munmap(11)` `mprotect(10)` `brk(12)` `memfd_create(319)` `shmget/shmat/shmctl/shmdt(29/30/31/67)` | kernel Frame + `memd` + `easy-alloc`；linuxserver `ShmFile` 持有 Frame | ✅ 匿名/共享由 Frame cap 复制；✅ 文件映射：FileMap 经 FsSession `OP_PAGE_GET/OP_PAGE_PUT` 走共享 Frame 页协议（vfsprobe QEMU 验证）；大页（2 MiB）已有 |
| 线程/进程 | `clone(56)` `fork/vfork/clone3(57/58/435)` `execve(59)` `exit/exit_group(60/231)` `wait4(61)` | kernel TCB/SC/VSpace/CNode（用户态构造）；`init` 的 `IF_INIT_CTL`（`OP_SPAWN/KILL/WAIT`） | 🟡 无内核 fork；linuxserver 自建 TCB/VSpace 实现；✅ `clone(CLONE_VM)` 共享 VSpace 机制已由 ktest `tcb_shv_*` 核对（两个 TCB 同一 VSpace root，共享内存可见；kernel `shared_vspace`） |
| 同步 | `futex(202)` | kernel Notification（`wait`/`nbsend`）+ `timerd`（超时）+ `easy-svc::futex`（`FutexWaiter`/`FutexWait`） | ✅ 用户态 futex 状态机 + 带超时等待已提供（`easy-svc::futex`）；linuxserver 接入即可 |
| 信号 | `rt_sigaction(13)` `rt_sigreturn(15)` `kill(62)` `tkill/tgkill(200/234)` `signalfd4(289)` | kernel fault endpoint（`fault_ep`）/Notification；用户态信号队列 | ✅/🟡 用户态投递；✅ 跨 zone 信号授权：`easy-svc::signal`（SignalSet/SignalTable 待处理集语义）+ `zoned OP_ZONE_SIGNAL/TAKE`（admin；同 zone 允许，跨 zone 需已声明边否则 EPERM，zoneprobe QEMU 验证） |
| 定时器 | `nanosleep/clock_nanosleep(35/230)` `clock_gettime(228)` `gettimeofday(96)` `time(201)` `setitimer/getitimer(38/36)` `timerfd_create/settime(283/286)` | coreland `timerd`（`IF_TIMER`，`now_ns`）；无内核 sleep | 🟡 sleep 靠 yield 轮询 timerd（内核无 timer notification/sleep 系统调用；等价定时能力由 MCS `TCB_SetTimeoutEndpoint` 的 `wait_mcs` 提供）；timerfd 在 linuxserver 用户态 |
| 轮询/事件 | `poll/ppoll(7/271)` `select/pselect6(23/270)` `epoll_create1(291)` `epoll_ctl(233)` `epoll_wait/pwait(232/281)` `eventfd2(290)` | linuxserver 用户态 fd 表；Notification 唤醒 | ✅ 用户态（fd 表 + 等待队列） |
| 管道 | `pipe/pipe2(22/293)` `dup/dup2/dup3(32/33)` | linuxserver 用户态（内存缓冲）；无内核管道 | ✅ 用户态 |
| 套接字 | `socket(41)` `connect(42)` `accept/accept4(43/288)` `sendto/recvfrom(44/45)` `sendmsg/recvmsg(46/47)` `shutdown(48)` `bind(49)` `listen(50)` `getsockname/getpeername(51/52)` `socketpair(53)` `setsockopt/getsockopt(54/55)` | coreland `netd`（`IF_NET_REQ`，smoltcp TCP/UDP，per-badge ACL）；`virtio-netd` | ✅ TCP/UDP 数据面；✅ AF_UNIX `socketpair` + `SCM_RIGHTS`（`unixd` IF_AF_UNIX=25，能力作为 seL4 extra cap 传递 + 跨 zone `zoned OP_CHECK_EDGE`，unixprobe QEMU `UNIX_SMOKE_PASS`）；abstract unix socket 仍在 linuxserver 用户态 |
| 权限/身份 | `setuid/setgid/setreuid/setregid/setresuid/setresgid/getresuid/getresgid(105/106/113/114/117/118/119/120)` `prctl(157)` `arch_prctl(158)` `setrlimit/prlimit64(97/302)` | 无内核 uid/gid；linuxserver 用户态模拟 | ✅ 用户态模拟（capability 是真正权限） |
| 进程信息 | `uname(63)` `getrlimit(97)` `sched_getparam(143)` `sched_getaffinity(204)` `getrandom(318)` | `virtio-rngd`（`IF_RNG`）；linuxserver 合成 | ✅ `uname` 合成；`getrandom` 需 `IF_RNG` |
| 设备/图形 | `ioctl(16)`（含 DRM/fb0/evdev） | `displayd`（`IF_DISPLAY_MGR`/arena Frame）+ `virtio-gpud`；`virtio-inputd` | 🟡 DRM/evdev 在 linuxserver `drm_virt.rs` 虚拟化；真实 GPU 加速未做 |
| inotify | `inotify_init1/add_watch/rm_watch(294/254/255)` | linuxserver 用户态（无内核 inotify） | ✅ 用户态 |
| 其他 | `fcntl(72)` `statfs/fstatfs(137/138)` | linuxserver 用户态 | ✅ |

## 2b. 机制层交付清单（P3.2，linuxserver 接入前的“统一机制”）

> 只改 coreland/kernel；linuxserver（unixulator）与 easy-os-zone 不在本仓库，接入是后续。
> 每一项都有 host 单测（`easy-svc` lib tests 51/0）或 QEMU 回归。

| Linux 语义 | easyos 机制（coreland） | 位置 | 测试 |
|---|---|---|---|
| futex 等待 + 超时 | `easy-svc::futex::FutexWaiter::wait` / `wait_sleep` / `wait_mcs`；`FutexWait` 状态机（wake 优先于超时） | `easy-svc/src/futex.rs` | host `futex` 单测；`mcs_timeout_classification` |
| file-backed mmap | `easy-svc::filemap::FileMap`：4 KiB Frame 映射 + `load`/`flush` 文件页 + `frame_cap` 跨任务共享（零拷贝） | `easy-svc/src/filemap.rs` | host `filemap` 单测（对齐/边界/脏标记） |
| 持久可写 FS | `easy-svc::fs::persist` + `OP_SYNC_OVERLAY`/`OP_RESTORE_OVERLAY` + `vfsd::Overlay::sync_to_lower`/`restore_from_lower`；`vfsd` 启动自动 restore | `easy-svc/src/fs.rs`、`vfsd/src/lib.rs`、`vfsd/src/main.rs` | host `sync_then_restore_roundtrip`/`overlay_sync_restore_roundtrip`；QEMU `PERSIST_SMOKE_PASS` |
| SCM_RIGHTS / fd 传递 | `easy-svc::futex::ScmRights`：fd 列表 pack/unpack/take_one + `from_frame`/`frame_cap`（Frame cap 经 seL4 extra cap 传递）；`ScmRights` 容量 = `MSG_MAX_EXTRA_CAPS`(3) | `easy-svc/src/futex.rs` | host `scm_rights_pack_unpack_roundtrip` |
| 跨 zone 信号/cap 解析 | `easy-svc::name::zone_name_hash`（`zone::name`）+ `NameClient::register_in_zone`/`resolve_in_zone`/`unregister_in_zone`；`ZoneMgr::declare_edge`/`edge_allowed`（manifest 声明的跨 zone 边）+ `zoned` `OP_DECLARE` | `easy-svc/src/name.rs`、`easy-svc/src/zone.rs`、`zoned/src/main.rs` | host `zone_qualified_names_are_distinct`、`cross_zone_edges_are_opt_in` |
| IOMMU 域 × zone | `platformd` `OP_DOMAIN_DESTROY`；`zoned` `OP_BIND_DOMAIN`/`OP_DESTROY_ZONE`（zone 退出销毁域 + IOTLB 失效） | `platformd`、`zoned`、`easy-svc/src/zone.rs` | host `zone_domains_are_bound_and_cleared`；QEMU microvm/q35 `ZONEPROBE_OK` |
| 阻塞 sleep | `timerd` `OP_SLEEP_MS` 用 `yield_now`（调度器等待，不 busy-spin） | `timerd/src/lib.rs` | host `sleep_waits_for_deadline` |

## 3. 缺口与优先级（对应 P3-PLAN §10.2–10.6）

1. **futex 超时/等待队列**（10.3）：目前 linuxserver 用 Notification + yield 轮询；缺“带超时的等待”原语（kernel MCS `tcb_set_timeout_endpoint` 存在，可接 timerd Notification）。
2. **持久可写文件系统**（10.2/§3）：overlay 是内存；`minixfsd` 可写但不在默认 rootfs，需接 `vfsd` 的 upper 持久化或引入 ext4（P3-PLAN §3）。
3. **mmap 文件映射**（10.2）：匿名/共享 Frame 已支持；`easy-svc::filemap::FileMap` 提供 file-backed mmap 机制（4 KiB Frame 映射 + `load`/`flush` 文件页 + `frame_cap` 跨任务共享），host 单测覆盖；剩余是 linuxserver 接入 `FileMap`。
4. **跨 zone 信号/SCM_RIGHTS**（10.5）：依赖 cap 传递（seL4 额外 cap）与 `named` 的 zone 命名；需与 `zoned`（P3-PLAN §9.6）一起做。
5. **AF_UNIX / socketpair**：linuxserver 用户态已做（`SCM_RIGHTS`），核对与 `netd` 的边界即可。
6. **ioctl/DRM**：`drm_virt.rs` 虚拟化；真 GPU（virgl/DRM render node）不在本阶段。

## 4. 结论

- **内核不需要为 POSIX 加任何 syscall**：linuxserver 的全部调用面已由 seL4 ABI（TCB/VSpace/Frame/Endpoint/Notification）+ coreland 服务（fs/net/display/input/mem/timer/platform）承载；缺口集中在**用户态服务实现**（futex 超时、文件映射、持久 FS、跨 zone cap 传递）。
- 这与 easyos 的分层一致：**kernel 只做机制，POSIX 语义在 ring 3 的 linuxserver**。
