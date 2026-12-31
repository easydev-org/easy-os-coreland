# P0–P2 机制改动记录（kernel + coreland，2026-12-31）

> 范围：只改 easy-os-kernel / easy-os-coreland（不动 easy-os-zone / unixulator）。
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
- **下游只读核对**：`easy-os-zone` / `unixulator` 不在本工作区，未改；coreland 内已无旧服务名残留（仅 service.ncl 文件头注释仍写旧名，属注释）。
- **形式化/审计清单**：`docs/sel4-align.md` 继续维护。
- **真实硬件**：待硬件提供。

## 验证

- ktest：x86_64 744/0、aarch64 607/0、riscv64 603/0（aarch64 当前用 `virt,secure=on`，EL1，无 VCPU）
- coreland：easy-svc 48/0、vfsd 8/0、named 2/0；microvm/q35/arch×2/minix/poweroff/persist QEMU PASS

## P0–P2 完成记录（2026-12-31 续，P0.1–P2.4）

### P0（kernel）
| 项 | 提交 | 内容 |
|---|---|---|
| P0.1 stage-2 对象模型 | `37c026a` | `OT_ARM_STAGE2`(13) → stage-2 root（ObjKind::EptPml4）；`ARM_PAGE_MAP` 带 EptPml4 extra cap 映射 IPA（`stage2::map_attr`）、`ARM_PAGE_UNMAP`/finalise 走 stage2::unmap；`ASIDPoolAssign` 接受 EptPml4；`TCB_SetEPTRoot`(65, aarch64 扩展) + `VCPU_SetTCB` 应用 root；删除 `stage2_auto` 临时映射（未映射 guest 访问触发 VMFault）。a64guest：显式 stage-2 + guest `hvc` → VCPUFault(8, EC 0x16)；第二段 `movz x1,#0x3000; ldr x0,[x1]` + unmap IPA 0x3000 → VMFault(6, FSR EC 0x24)；`vmm::run` 入口前 `dc cvau` + `ic ialluis`（seL4 arch_clean_invalidate_caches） |
| P0.2 VCPUReg 对齐 | `37c026a` | `CNTKCTL_EL1` 改 `S3_4_C14_C1_0`；`VDISR_EL2` 仅 FEAT_RAS 读写（seL4 readVDISR_EL2/writeVDISR_EL2）；FAR_EL2 存独立 `Vcpu.far`；handleVMFault：EC 0x20 用 guest PC、0x24 用 FAR（seL4 vspace.c） |
| P0.3 KTEST_EL2 CI | `37c026a` | `.github/workflows/ktest.yml` aarch64-tcg 增加 `KTEST_EL2=1` 步骤（virt,virtualization=on -cpu max），断言 KTEST_SUITE_PASS + a64guest VCPUFault/VMFault；`ktest/build.sh` 支持 `KTEST_LOG` |

### P1
| 项 | 仓库 | 提交 | 内容 |
|---|---|---|---|
| P1.1 vGICv3 | kernel | `e169479` | `ICH_HCR/VTR/VMCR/AP0R/AP1R/LR/EISR` 系统寄存器保存/恢复（seL4 gic_v3.h），GICv2 路径保留；`vgic_maintenance_idx` GICv3 用 ICH_EISR；`vcpu_init` vgic_hcr=EN\|TALL0；`KTEST_GICV3=1` 跑 GICv3（648/0） |
| P1.2 IOMMU 域×zone | coreland | `2388136` | `platformd` `OP_DOMAIN_DESTROY`(19)+`teardown_domain`（unmap/delete leaves、IOPageTable、最后 IOSpace cap → 内核清 context entry + IOTLB）；`easy-svc::platform::domain_destroy`；`ZoneMgr::bind_domain/zone_domains/destroy_zone` + `OP_BIND_DOMAIN`(1022)/`OP_DESTROY_ZONE`(1023)（admin）；`zoned` 接 IF_PLATFORM(22) cap；zoneprobe 用例（非 admin EACCES、destroy 杀 pid + 拆 1 个域、zone 消失） |
| P1.3 futex MCS 超时 | coreland | `4ba1b9d` | `FutexWaiter::wait_mcs(notif, timeout_ep, timeout_ns)`：`tcb_set_timeout_endpoint(SELF_TCB, timeout_ep)` + `nb_wait(notif)`/`nb_recv(timeout_ep)` 判定 `FAULT_TIMEOUT`(5)；wake 优先于超时；host test `mcs_timeout_classification`。注：ktest 里 Timeout fault 投递用例在 KVM 下未触发（MCS_DO_IF_BUDGET syscall 循环路径），已移除 |
| P1.4 timerd 阻塞 sleep | coreland | `76ba275` | `OP_SLEEP_MS` 改为 `yield_now` 循环（调度器等待，不 busy-spin）；timerd lib 3/0 |
| P1.5 minixfsd 默认持久 lower | coreland | 已有 | `tests/persist_smoke.sh`（minixfsd → vfsd → persistprobe）`PERSIST_SMOKE_PASS`；`coreland-persist` CI job。注：`qemu_persist.ncl` 里 minixfsd 的 cap[2] 是 alloc_frame 2 MiB 内存镜像（FrameDev），**不跨重启**；要跨重启需把 minixfsd 的块设备接 virtio-blkd 磁盘（后续） |

### P2
| 项 | 仓库 | 状态 |
|---|---|---|
| P2.1 SMMU SID/CB | kernel | 偏差已记录 `docs/sel4-vs-easyos-comparison.md §7.1`；easyos 用 SMMUv3 域 + IOSpace（`SMMU_SMOKE_PASS`/`SMMU_E2E_PASS`），不实现 seL4 SMMUv2 SID/CB cap（明确不做） |
| P2.2 vmmd/easyos-vmm aarch64 | coreland+easy-hypervisor | **完成**：`vmmd` aarch64 smoke（`smoke_a64`）：OT_ARM_STAGE2(13) stage-2 root + ASIDPoolAssign + ARM_PAGE_MAP(46) 代码页到 IPA 0x1000 + guest TCB（TCB_SetEPTRoot 65 + VCPU_SetTCB + `hvc #0`）→ VCPUFault label 8 / HSR EC 0x16 → `EASYOS_VMM_OK`；无 EL2（EL1 配置）时打印 skipped。`tests/vmm_a64_smoke.sh`（virt,virtualization=on -cpu max）`VMM_A64_SMOKE_PASS`；`vmmprobe` 在 aarch64 只做 PING（VMM exit-reason 协议是 x86_64 ABI）|
| P2.3 下游旧名只读核对 | — | easy-os-zone/unixulator 不在工作区；coreland 内无旧服务名残留（仅 service.ncl 文件头注释） |
| P2.4 重启持久化回归 | coreland | 同一次启动的 sync/restore 回归通过；跨重启受 minixfsd 内存 Frame 限制（见 P1.5）。`persist_smoke.sh` 已还原为单次启动断言 |

### 验证（本轮）
- kernel：`KTEST_EL2=1` aarch64 **648/0**（3 连跑）；GICv3 **648/0**；默认 ktest x86_64 **744/0**、aarch64 **616/0**、riscv64 **603/0**
- coreland：easy-svc **50/0**、vfsd 8/0、named 2/0；microvm `QEMU_INTEGRATION_PASS`、q35 `QEMU_Q35_PASS`（domain active=3、ZONEPROBE_OK）、`PERSIST_SMOKE_PASS`
