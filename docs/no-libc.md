# easyos 原生系统不支持 libc（2027-01-01 决定）

- **原生 easyos 组件（coreland / userland / lator）都是 `no_std` Rust**，通过
  `easy-svc` 的 session/typed client 通信；coreland **不提供** C ABI 薄层、
  `easy-svc-c`、`easy_svc.h` 或 C 示例服务（原 P1-6 已撤销并删除）。
- **C/C++ 原生运行时（libc / libstdc++ / POSIX 语义）由各 lator 自己实现**：
  - `linuxserver` 给 Linux guest 提供 Linux ABI（guest 自带 musl/glibc 静态链接）；
  - `freebsdserver`（`crates/freebsd-lator`）给 FreeBSD guest 提供 FreeBSD ABI；
  - `windulator` 给 Windows guest 提供 Win32 ABI。
- coreland 只保留 ABI 中立的机制（`easy-abirt`）和共享服务框架（`easy-svc`），
  不引入任何 POSIX/C 语义。
