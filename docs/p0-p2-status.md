# P0–P2 机制改动记录（kernel + coreland，2026-12-31）

> 范围：只改 easy-os-kernel / easy-os-coreland（不动 cube / unixulator）。
> kernel 改动均对照 `ref/sel4` 源码。

## P0

| 项 | 仓库 | 提交 | 内容 |
|---|---|---|---|
| zoned admin 门禁 | coreland | `dc0488d` | init 用 `cnode_mint` 给 `IF_ZONE_CTL`(13)→badge 1、`IF_ZONE_ADMIN_CTL`(23)→badge 2；`zoned` 的 `admin = req.badge == 2`（之前 `let admin = true`）；`zoneprobe` 恢复非 admin `EACCES` 断言 |
| vfsd 启动自动 restore | coreland | `dc0488d` | `vfsd` 启动时若 lower 有 `/var/lib/easyos/upper.img`，`restore_from_lower` 回放（重启后写入仍在）；`PERSIST_SMOKE_PASS` |
| aarch64 VCPU 入口/退出 | kernel | `0e111a0` | 对照 seL4 `Arch_switchToThread→vcpu_switch` / `handleVCPUFault→seL4_Fault_VCPUFault_new(hsr)`：绑定 VCPU 的线程激活即进 guest（`return_to_user_core` → `vmm::run`），退出 `exit_fault(esr,far)` → `FAULT_VM`/`FAULT_VCPU_FAULT` 交 `fault_ep`；`_start` 兼容 EL3（secure=on）与 EL2（`virtualization=on`，VHE） |

## P1

| 项 | 仓库 | 提交 | 内容 |
|---|---|---|---|
| 跨 zone 边授权 | coreland | `50ffc69` | `ZoneMgr::declare_edge/edge_allowed`（MAX_EDGES=16）；`zoned` `OP_DECLARE`（admin）；host test `cross_zone_edges_are_opt_in` |
| named zone 名回归 | coreland | `50ffc69` | `named` host test `zone_qualified_names`（`zone::name` 哈希互异，只解析已注册 zone） |
| futex sleep 等待 | coreland | `50ffc69` | `FutexWaiter::wait_sleep`：有界等待用 `timerd` sleep 回调分片阻塞，每片后检查 wake |
| aarch64 VCPU 文档对齐 | kernel | `104251b` | `docs/sel4-align.md` 记录 aarch64 VCPU 激活进入/退出投递与 EL2/EL3 启动入口 |

## P2（进行中 / 已核对）

- **IOMMU 域×zone**：`platformd` 的 `OP_DOMAIN_*` 已存在；q35 intel-iommu（`domain active=3`）与 arm smmuv3（`SMMU_SMOKE_PASS`/`SMMU_E2E_PASS`）已有回归；"zone 退出销毁域"用例待补。
- **下游只读核对**：`easy-os-cube` / `unixulator` 不在本工作区，未改；coreland 内已无旧服务名残留（仅 service.ncl 文件头注释仍写旧名，属注释）。
- **形式化/审计清单**：`docs/sel4-align.md` 继续维护。
- **真实硬件**：待硬件提供。

## 验证

- ktest：x86_64 744/0、aarch64 607/0、riscv64 603/0（aarch64 当前用 `virt,secure=on`，EL1，无 VCPU）
- coreland：easy-svc 48/0、vfsd 8/0、named 2/0；microvm/q35/arch×2/minix/poweroff/persist QEMU PASS
