# Role → 类型化 Session 迁移提案

## 背景（基于当前代码事实）

现状：`manifest::role` 是 `u32` 枚举（1..10），init 用 `match role { ... }` 把每种
组件的 **固定 cap 布局**（按 `CAP[n]` 下标）硬编码委托给孩子。存在三个具体问题，
都不是设计洁癖，而是已经发生/即将发生的工程债：

1. **编号撞车**：issue #13 要求 `VMM=8`，但 8 已被 `NETCLIENT` 占用，只能把 VMM
   挪到 10，产品侧 mkrootfs 脚本必须跟着改。加一个组件的成本 = 改全局编号。
2. **init 与组件 cap 布局强耦合**：`role::GPU` 按 `CAP[5]`(device)/`CAP[1]`(fb)/
   `CAP[3]`(notif) 这些**下标**授权。组件换能力顺序就得改 init。成熟系统
   （Genode/seL4-CAmkES）是组件按**接口类型**要 session，init 只按类型路由。
3. **两套机制并存 + 两份实现**：
   - `need: CapNeed` 位图（CLOCK/FRAMEBUFFER/PAGE/DEVICE_NET…）**几乎没人用**——
     真实 manifest 全是 `need=0`，全走 role。
   - init 里 **`grant()`（164 行，spawn 时用）和 `grant_role()`（67 行，reconcile
     时用）是两份重复的 role 分发**，改一处漏一处。
   - `role::FS(5)`/`role::BLK(6)` 在 init 的 `grant()` 里是**空分支**——真正装配在
     bootinit。role 表名不副实。

结论：role 枚举是"历史拼装"，不是自洽设计。短期能跑，长期随组件增加变脆。

## 目标模型（Genode 风格，capability-based）

把"组件 = 一个整数身份 → 固定 cap 布局"改成"**组件声明它要哪些 session（按接口
类型），init 按类型把 init 持有的能力路由给它**"。核心两条：

- **接口类型（Interface）** 取代 role 整数：`Fb`、`InputRing`、`InputNotif`、
  `DisplayNotif`、`GpuDevice`、`InputDevice`、`NetDevice`、`BlockDevice`、
  `Clock`、`Framebuffer`、`FileSystem`、`TcpTerminal`、`GuestRam`、`Disk`、
  `ScratchPage`。
- **能力路由表（route）** 取代 `match role`：manifest 明确列出每个服务要的
  接口 + 可选参数（大小、对端服务名、只读/读写）。init 遍历做 `mint/copy`。
  没有全局编号，加组件只改它自己的 manifest 条目。

## 迁移方案（保持可增量、可回退）

### Phase 0 — 去重（低风险，先做）
把 init 的 `grant()` 和 `grant_role()` 合并成**唯一一个** `wire(svc, target)`。
现状两份逻辑如果已经漂移，这是隐患；合并后减少一半维护面。
**工作量：小（半天）。风险：低（纯重构，行为不变）。**

### Phase 1 — 统一声明机制（核心）
manifest v3：把 `(need u32, flags, role)` 换成**接口列表**：
```
per service:
  name, path, persist,
  n_ifs,
  n_ifs x { if_type u16, flags u16 (RO, RW), arg_len u8, arg bytes (size/peer-name) }
```
- 保留 role 字段做**兼容期别名**：v3 parser 若看到 role≠0 且 n_ifs==0，就把该 role
  翻译成等价的接口列表（一张静态表 `role -> [Interface; N]`）。这样**现有
  mkrootfs / 测试脚本一行不改**，逐步迁移。
- init 的 `wire()` 改成遍历 `svc.ifs`，每个接口用 `grant_interface(if_type, flags, arg, target)`
  授权。`grant_interface` 就是一个 `match if_type { ... }`（键是接口类型，不再
  是组件身份）。

**工作量：中（2–3 天）。风险：中——但用"role→接口"兼容表可做到零脚本改动。**
关键收益：从"按组件身份硬编码布局"变成"按接口类型授权"，消除编号撞车与布局耦合。

### Phase 2 — FS/BLK 归位（消除名不副实）
把 bootinit 里装配 FS/BLK 的逻辑（50/51、60/61、数据页）表达成
`BlockDevice` / `FileSystem` 接口，让 init 统一 wire（或至少让 role::FS/BLK 的
空分支真正生效，删掉 bootinit 的重复装配）。
**工作量：中（2–3 天）。风险：中（动启动链，需回归覆盖 boot）。**

### Phase 3 — 多客户端 session（可选，长期）
现在 fs/net 都是"单客户端"（一个数据页 + 一对端点）。成熟形态是 session 工厂：
每个客户端 `open_session` 拿到独立 dataspace + 端点。这对应 issue 里"fs 通道被
串行化"的根问题。
**工作量：大（1–2 周）。风险：高。放到功能成熟后做。**

## 建议执行顺序

1. **Phase 0（去重）** — 立刻做，纯收益，无行为变化。
2. **Phase 1（接口化 + role 兼容表）** — 主线，解决你关心的"和成熟 OS 不一致"。
3. Phase 2、3 视 VMM/多客户端需求再排。

## 具体接口化对照（role → 接口列表，用于 Phase 1 兼容表）

| role | 等价接口列表 |
|---|---|
| GPU(1) | GpuDevice(RW), ScratchPage(RW), Framebuffer(RW), DisplayNotif(RECV) |
| INPUT(2) | InputDevice(RW), ScratchPage×2(RW), ScratchPage(RO cfg), InputRing(RW), IrqNotif(RECV), InputNotif(SEND) |
| COMPOSITOR(3) | Framebuffer(RW), InputRing(RW), InputNotif(RECV), DisplayNotif(SEND), ClientEp(RECV) |
| CLIENT(4) | ClientEp(SEND) |
| FS(5) | FileSystem{req=50,rep=51}(SEND/RECV), DataPage(RW) |
| BLK(6) | BlockDevice{req=60,rep=61}, QueuePage, DataPage |
| NET(7) | NetDevice(RW), ScratchPage×4, TcpService{req,rep}(RECV/SEND) |
| NETCLIENT(8) | TcpClient{req,rep}(SEND/RECV) |
| FETCH(9) | TcpClient{req,rep}, FileSystem{50,51}, DataPage |
| VMM(10) | GuestRam(256M,RW), Disk(64M,RW), FileSystem{50,51} |

注：上表就是 Phase 1 兼容期的静态翻译表——**行为与今天完全等价**，只是声明从
整数换成接口列表，为后续去掉整数做准备。

## 这份提案不做什么

- 不改 kernel（kernel 本来就已经是 policy-free 的能力分发，没问题）。
- 不一次重写 bootinit（Phase 2 才动，且需 boot 回归）。
- 不引入 session 工厂（Phase 3，属独立大工程）。
