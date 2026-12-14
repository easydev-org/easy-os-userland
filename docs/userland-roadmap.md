# easyos userland — 现状盘点与「兼容层 / 编排工具」路线评估

> 读者：easyos 项目负责人。目的：在**不动 hypervisor** 的前提下，评估 userland 还能往哪走，
> 并回答两个具体问题：
> 1. 要不要做一个完整的 Linux / FreeBSD **兼容层**？
> 2. 要不要做一套原生的、类 k8s 的**容器 / VM 编排工具**？
>
> 结论先行：**两者都能做，但都不该"现在"从零重造**。真正该先补的是 3 个基础 server
> （进程/内存抽象层、fd 语义层、网络协议栈），它们是上面两条路共同的、绕不开的前置。
> 本文给出证据、路线和优先级。

---

## 0. 一句话现状

easyos 是一个 **capability 微内核（seL4 风格）+ 全 ring-3 服务**，**没有 POSIX、没有 libc**。
userland 全部是 `no_std` Rust，通过 `int $0x80` 走类型化 syscall，服务间用 IPC + 能力传递通信。
当前 userland 已有一批真实可跑的 server / driver（blk/net/gpu/input/fs/console/timer/Wayland 合成器），
以及一个声明式 init + manifest。**没有** file descriptor、没有进程树、没有 socket/网络协议栈、
没有文件系统 VFS、没有信号/线程组的完整语义。

---

## 1. 架构事实（全部来自代码，非推测）

### 1.1 内核 syscall 面（`easy-os-kernel/src/idt.rs`）
内核只暴露 **能力原语**，不是 POSIX：

- **IPC**：`SEND / RECV / SENDV / RECVV / RECVV_NB / CALL / CALLV / REPLY / REPLY_RECV`（消息 + 能力传输）
- **对象/内存**：`OBJ_CREATE / UNTYPED_CREATE / UNTYPED_RETYPE / UNTYPED_SPLIT / REGION_CREATE /
  REGION_MAP / VSPACE_MAP / MAP_FRAME / MAP_INTO / SHARED_MAP / SHARED_PHYS`
- **任务/线程**：`TASK_CREATE / THREAD_CREATE（共享 CR3） / TCB_CONFIGURE / SC_CONFIGURE /
  TCB_BIND_RUN / SET_SCHED_CONTEXT / TICKS_RUN（MCS 计费）`
- **能力**：`CAP_DERIVE / CAP_REVOKE / CAP_COPY / CAP_FIND / GRANT / SEND_CAPS / CAP_OBJID`
- **故障监督**：`SET_SUPERVISOR / FAULT_INFO / TASK_KILL / TASK_RESUME`
- **设备**：`PLATFORM_DEVICE / DEVICE_MAP / IRQ_BIND / NOTIFY / WAIT_NOTIFY`
- **VMX**：`VCPU_CREATE / VCPU_RUN / VCPU_VMREAD/WRITE / VCPU_TRAPIO / VCPU_SETMSRSHADOW / MSR`
- **杂项**：`LOG / EXIT / YIELD / SLEEP / SPAWN / WAIT / PUTS / CONSOLE_PUT`

能力对象种类 `ObjKind`：`Endpoint / SharedPage / Device / SharedRegion / Notification / Untyped /
Tcb / SchedContext / VSpace / Vcpu / Frame / ClockPage`。

**关键缺失（相对 POSIX）**：没有 `open/read/write/close`、没有 `fork/exec/wait4`、
没有 `mmap/brk`（有能力版 `MAP_FRAME/VSPACE_MAP`，但语义不同）、没有 `signal`、没有 `socket`、
没有 `pipe`、没有 `getpid/uid/gid`、没有 `ioctl`、没有 `poll/select`。

### 1.2 任务/地址空间模型（`src/sched.rs`, `src/user.rs`）
- `MAX_TASKS = 64`。每个 task 有**独立 CR3**（`user::build` 分配新 PML4 + **独立物理页**）。
- **没有 COW**（grep 无 `cow/refcount`）：每个 task 的代码/数据段是**复制**进的（`copy_nonoverlapping`），
  不是共享映射。这对"容器"意味着：同一镜像跑 N 个实例 = N 份物理内存。
- 有 `THREAD_CREATE`：线程**共享**调用者 CR3（seL4 VSpace 共享）——这是"同地址空间多线程"的基础。
- 有 `MAP_INTO`：supervisor 可以把一个 shared page **映射进别的 task 的地址空间**——这是
  "跨进程共享内存/注入"的机制，容器共享只读镜像层可以基于它做。
- 用户段统一链接在 `USER_BASE = 0x8000000000`（512 GiB），**所有程序同基址**，
  所以一个地址空间一次只能装一个这样的 ELF 布局（除非用 VSpace 组合，见 §4）。

### 1.3 userland 运行时（`easy-os-libeasyrt`）
`libeasyrt` = 上述 syscall 的类型化安全封装（唯一 `unsafe`）。高层封装包括：
`spawn / thread_create / call / reply / rpc / serve / send_cap / region_* /
create_notification / irq_bind / map_shared / clock_* / find_cap_*`。
**没有**任何文件/套接字/进程相关的封装——因为它下面就没有这些 syscall。

### 1.4 stdcompat（`easy-os-stdcompat`）
一个 **tokio 风格但无 POSIX** 的 `no_std` 兼容层：`block_on`、`Instant/Duration`（基于 vDSO clock）、
`Mutex/Condvar`、真线程 `spawn_on_stack`、`park/unpark`、`Bump` 全局分配器（untyped 支撑，
`Box/Vec/Arc` 可用）、以及**空的壳** `io{Read,Write,Sink}`、`process{id}`、`env{var,var_os}`、
`collections`。注意这些是**名字兼容、语义桩**：`env` / `process` 基本是占位。
这层是未来"让现有 Rust 生态代码少改就能编"的抓手，但目前覆盖极窄。

### 1.5 已有 server / driver（`easy-os-servers`）
真实、可跑的（不是 demo）：
- **驱动**：`virtio_blk_rs`（块，ep60/61）、`virtio_net_rs`（网 TX+RX，ep80/81，**内核零网络代码**）、
  `virtio_gpu_rs`、`virtio_input_rs`（后两者 persistent）
- **存储**：`easyfs_rs`（唯一磁盘格式 `EASYFS03`：多扇区文件表 + 目录项，ep50/51；
  PATH_OPEN/READ_CHUNK/OPEN/CREATE/WRITE/MKDIR/READDIR/UNLINK/STAT，可写；无 inode，目录即带 DIR 位的路径项）
- **桌面**：`wayland_compositor_rs` + 原生 Wayland 协议栈（`wayland/`，无 libwayland）+ `wlprobe`
- **系统**：`init_rs`（声明式 init：解析 manifest、按 need 授权、spawn、故障监督、persistent/task 区分）、
  `consoleserver_rs`（控制台策略）、`timerserver_rs`（IRQ0 → Notification）
- **VMM**：`vmm_rs`（最小 x86_64 long-mode + EPT）、`easyemu_vmm_rs`（完整 VMM 作为 ring-3 server）
- **能力/IPC 测试矩阵**：cap/shm/vec/replycap/badge/epobj/mcs 等一串 demo（证明原语可用）

### 1.6 编排侧（`easy-vm`，已在别处）
`easy-vm` 已经是"**microvm guest 的 Python 编排 + CI**"：38 个 guest、`_lib/hypervisor.py`
直接拉起 `easy-hypervisor`、按 `SMOKE` 数据断言、ghcr 推送镜像。它跑在**宿主机（Linux + /dev/kvm）**，
不是在 easyos 内部。这点非常重要，见 §5。

---

## 2. 问题一：要不要做完整 Linux / FreeBSD 兼容层？

### 2.1 两条"兼容"路线，含义完全不同

| 路线 | 含义 | 代价 | 和 easyos 理念的关系 |
|---|---|---|---|
| **A. 系统调用兼容层（WSL1 / Linuxulator 式）** | 让**未修改的 Linux/FreeBSD 二进制**直接跑在 easyos 上：实现一个 `sys_*` 翻译层，把 `open/read/mmap/fork/socket` 映射到内核能力 + server | **极大**：要 100+ 个 syscall 语义、VFS、网络栈、信号、进程树、`/proc`、`/dev`… 等于在微内核上重造一个内核 ABI | 违背微内核"无 POSIX"的立身之本；且与现有 VMM 思路重叠 |
| **B. 用户态兼容库（musl-on-easyos / newlib port 式）** | 让**源码**可以用接近 POSIX 的 API 重新编译到 easyos（自己写一个 `libc` 外壳，底座是 libeasyrt） | **中**：只需实现 libc 的**子集**，一个 `open` 就翻译成"向 fs server 发 IPC 要一个 handle 能力" | 契合：能力语义天然比 fd 更强；生态源码可复用 |

### 2.2 诚实结论

**不要做 A（完整 syscall 兼容层）。** 理由：
- 你**已经有 VMM**（`vmm_rs` / `easyemu_vmm_rs` + 完整 `easy-hypervisor`）。要跑 Linux/FreeBSD 二进制，
  最省事、最正确的答案是**开一个 microvm 把它们跑起来**——这正是本项目 hypervisor 那条线在做的事，
  且已经 Linux 全绿、FreeBSD 到 multiuser。在微内核里再造一遍 Linux ABI 是**重复劳动且更差**
  （没有硬件隔离、没有现成驱动、没有 KVM 的性能）。
- 完整 Linux ABI 兼容是最难的那 10%（`clone` 语义、`epoll`、`io_uring`、`/proc` 的诡异行为、
  glibc 的 TLS/pthread、`ptrace`…），投入产出比极差。

**值得做的是 B 的一个受控子集**，而且应该一步到位地命名清楚——不是"Linux 兼容层"，
而是 **easyos 的 POSIX 风味 C ABI 外壳**（给"想移植现有 C/Rust 服务到 easyos 原生跑"的人用）。

### 2.3 B 落地需要什么（这就是"前置 server"的一部分）
一个 `libc-easyos` 外壳，底下要接：
- `open/read/write/close/stat/lseek` → 一个 **VFS server**（见 §3.1，目前只有 `easyfs` 只读 8 文件）
- `malloc` → stdcompat 的 Bump（已有，但需要真正的 `free`/多 arena）
- `pthread_create/join/mutex` → `THREAD_CREATE` + `Notification`（原语已有）
- `socket/connect/send/recv` → 一个 **网络协议栈 server**（§3.3，目前只有 `virtio_net` 裸帧）
- `fork/exec` → **不能**照搬（无 COW、无独立镜像加载语义）；改成 `posix_spawn` 风格（只能 spawn，无 fork）
- `getpid/signal` → 需要一个 **进程管理 server**（§3.2）

**关键洞察**：B 需要的前置，和"容器编排"需要的前置，**高度重叠**（见 §4）。所以真正该先做的是这批基础 server。

---

## 3. 无论走哪条路，都必须先补的 server（按依赖顺序）

### 3.1 【P0】VFS / 文件系统 server —— 现在的 `easyfs` 只是玩具
现状：`easyfs_rs` 读一个固定布局、**最多 8 个文件、只读、无目录、无写**。
要支撑"跑真实服务/装包/容器镜像"，至少需要：
- **目录树 + inode + 路径解析**（现在的协议是"按序号 cat 第 N 个文件"，不是路径）
- **写支持**（create/write/unlink/rename）——需要一个可写的块设备后端（virtio_blk 已有，需要 journal 或至少 crash-safe 的元数据）
- **权限/所有权**（哪怕最小：mode + owner cap）
- **handle 语义**：`open` 返回一个**能力**（fd 的微内核版），后续 `read/write` 用 handle，而不是每次都发路径
- **后备存储抽象**：ramfs / easyfs / 未来的 ext4-lite 或 tar 层，做成 trait（你现在已经有 `GuestMem` 那种 trait 思路，照搬）

> 这是 P0 中的 P0。没有它，兼容层 B 无从谈起，容器镜像层也无从谈起。

### 3.2 【P0】进程 / 服务管理 server（"内核的 /proc + init 之上"）
现状：`init_rs` 做了一次性 spawn + 故障监督，但**没有**：
- 进程树 / 生命周期查询（谁是谁的子进程、谁还活着）
- 统一的 `spawn(path, argv, env, caps)`（现在 spawn 是"内存里给一段 ELF"，没有"按路径从 fs 加载"）
- `argv/env` 传递约定（现在 `start_arg` 只有一个寄存器）
- 退出码/信号/故障的统一上报与重启策略（supervisor 原语有，缺策略层）
- 资源记账（谁用了多少 untyped/内存/CPU ticks——`TICKS_RUN` 已有，缺汇总）

> 这是"编排工具"的支点。现在的 init 是"声明式启动"，离"可管理编排"还差一个**服务注册表 + 控制面**。

### 3.3 【P1】网络协议栈 server（TCP/IP/UDP 在 ring 3）
现状：`virtio_net_rs` 只做**裸以太帧 TX/RX**（发一帧、收一帧），内核零网络代码。
要做任何联网服务/容器网络，需要在其上叠一个 ring-3 协议栈：
- ARP / IPv4 / ICMP / UDP / TCP（哪怕先 UDP + 最小 TCP）
- **socket 抽象**：端口绑定、连接、握手，暴露成"能力句柄 + IPC 端点"
- 这可以**极大借鉴 smoltcp**（纯 Rust、no_std、无 libc）——它是这条路的现实起点，不用自己写状态机。

> 注意：smoltcp 依赖 `managed`/`heapless`，都是 no_std 友好的纯 Rust crate，契合你"不 fork 外部 crate"的约束
> （它是依赖，不是 fork）。这是本项目最值得引入的现成件之一。

### 3.4 【P1】文件描述符 / handle 语义层（横切）
把"资源"统一成一种可传递的能力：文件、socket、pipe、eventfd、device 都对应一个
`Endpoint` 或 `SharedPage` + 一个类型 tag。这样：
- 兼容层 B 的 `read/write/poll` 可以统一翻译
- 容器可以把一组 handle 注入子服务
- 这是把"能力模型"变成"类 Unix 编程手感"的转换层，且不破坏能力安全

### 3.5 【P2】包/镜像分发 server
要"容器"，得能拿到镜像：从网络（HTTP over §3.3）拉 tar/OCI 层，解到 VFS（§3.1）。
不需要 docker——**OCI 镜像就是 tar+gzip+JSON**，纯 Rust 可解（`ruzstd` 你已经在 hypervisor 侧用了 zstd）。

### 3.6 现有可复用的（别重造）
- **IPC/RPC**：`libeasyrt` 的 `call/reply/serve/rpc` + `idl/idlgen.py` 已经是一套 IDL→RPC 生成器，
  新 server 都应该用它（calc/capd 已是范例）
- **异步**：stdcompat 的 `block_on` + executor（Phase A 已有）
- **分配器**：Bump（需补 free）
- **Wayland 合成器**：已经是"真实 native server"的样板，照它的结构写新 server

---

## 4. 问题二：要不要做原生类 k8s 的容器/VM 编排工具？

### 4.1 "容器"在 easyos 上意味着什么（先说清语义）
Linux 容器的本质是 **namespace + cgroup + overlayfs + chroot**——全是为"共享一个内核、互不信任"设计的补丁。
**easyos 天生就是"每个服务都是独立 task、能力最小化、IPC 显式授权"**，它**天然比容器更隔离**：
- 隔离 = 本来就是独立地址空间 + 只有被授予的能力（比 namespace 强）
- 资源限制 = MCS SchedContext（`SC_CONFIGURE` budget/period）+ untyped 配额（比 cgroup 更硬）
- 镜像 = VFS 里的一棵只读目录树 + `MAP_INTO` 共享只读页（比 overlayfs 更直接）

所以"容器"在 easyos 上不该是"模拟 Linux 容器"，而是 **"capability sandbox + 镜像 + 编排"**。
换句话说：**你不需要造 docker，你需要造一个"能力编排器"**。

### 4.2 类 k8s 的部分：哪些值得抄，哪些是包袱
值得抄的**概念**（不是代码）：
- **声明式 desired state + reconcile loop**（你 `manifest` 已经是声明式的雏形！）
- **Pod ≈ 一组共享 IPC 命名空间/网络的 task 组**（用 `Endpoint` 授权图 + 共享 net stack 会话表达）
- **Service ≈ 命名 endpoint + 负载分发**（IPC 路由，天然适合）
- **健康检查/重启**（supervisor + fault notification 已有原语）

包袱（**不要**抄）：
- YAML + kube-apiserver + etcd 那一整套控制面（对单机微内核是过度设计）
- CNI/CSI 插件模型（你的驱动是 server，直接授权即可）
- Linux 的 namespace/cgroup 补丁（你没有、也不需要这些历史包袱）

### 4.3 对 VM 编排：你其实已经有一半
- `easyemu_vmm_rs` 能把 VMM 作为 ring-3 server 跑；`vmm_rs` 是最小 VMM
- `easy-vm`（Python）已经在**宿主机**编排 microvm guest + CI
- 缺的是：**在 easyos 内部**有一个"VM 生命周期服务"：创建 VCPU 能力 → 加载 guest 镜像（从 §3.1 VFS）
  → 分配内存（untyped）→ 绑定 console（virtio-console / 串口）→ 暴露控制端点。
  这本质就是一个 **VMM-as-a-service** server，把 `easyemu_vmm_rs` 从"单实例 demo"升级成"可被编排调用的服务"。

### 4.4 诚实结论
- **编排工具值得做**，但**不是现在**、**不是 k8s 复刻**。它是 §3 那批 server 的**消费者**，
  没有 §3.1/§3.2/§3.3 它没有可编排的实体。
- 先做 **§3.1 VFS + §3.2 服务管理 + §3.3 网络** 这三个前置，编排层会**几乎免费**地长出来
  （因为 manifest + init + IPC 授权图已经是"编排"的骨架）。
- VM 编排是**最接近可交付**的一块：因为你已有 VMM server + hypervisor + guest CI，只差一个"服务化封装"。

---

## 5. 优先级路线图（建议）

```
P0  ① VFS server（路径/inode/写/handle）        ← 一切之上
    ② 服务管理 server（spawn-by-path, argv/env, 进程树, 重启策略）
    ③ handle/fd 语义层（横切，文件/ socket/pipe/event 统一成可传能力）

P1  ④ 网络协议栈 server（smoltcp 起步：UDP+最小TCP，socket 抽象）
    ⑤ VMM-as-a-service（把 easyemu_vmm_rs 变成可编排调用的 VM 生命周期服务）
    ⑥ libc-easyos 外壳子集（POSIX 风味的 C ABI，底座 = ①②③④）

P2  ⑦ 镜像分发（OCI tar 拉取 → VFS）
    ⑧ capability 编排器（manifest reconcile + Pod/Service/健康检查，学概念不学 k8s 代码）
    ⑨ 包管理 / 系统更新
```

每条都能**独立产出价值**，且不推翻现有架构。

---

## 6. 直接回答你的两个问题

1. **"必须做一个完整的 Linux 兼容层或 FreeBSD 兼容层吗？"**
   —— **不必，也不建议做"完整 syscall 兼容层"。** 要跑 Linux/FreeBSD 二进制，用你已有的 VMM 开 microvm
   是更优解（已经在做的线）。要做的是**受控的源码级兼容外壳**（libc-easyos 子集），服务于"把现有 C/Rust
   服务移植到 easyos 原生跑"，而不是"跑未修改的 Linux 程序"。

2. **"要做一套原生的类 k8s 容器/VM 编排工具吗？"**
   —— **值得做，但它是下游消费者。** 先补 **VFS + 服务管理 + 网络** 三个前置 server，编排层会自然长出
   （manifest/init/IPC 已是骨架）。VM 编排是最先能交付的（VMM server 已存在）。不要复刻 k8s 的控制面，
   只借"声明式 + reconcile + 健康检查"的概念。

**核心判断：easyos 的优势是"能力隔离"，所以它的"容器"应该是"能力沙箱编排"，不是"模拟 Linux 容器"。
先把 VFS / 进程管理 / 网络三块地基打好，兼容外壳和编排器都是这两块地基上的楼。**

---

## 附：现状证据索引
- syscall 面：`easy-os-kernel/src/idt.rs`（SYS_* 常量与分派）
- 任务/地址空间：`easy-os-kernel/src/{sched,user}.rs`（`MAX_TASKS=64`、独立 CR3、无 COW、`THREAD_CREATE` 共享 CR3、`MAP_INTO`）
- 运行时：`easy-os-libeasyrt/src/lib.rs`（唯一的 unsafe 层；无 fs/socket/process 封装）
- 兼容层：`easy-os-stdcompat/src/lib.rs`（tokio 风味 no_std；io/process/env 多为桩）
- 服务清单：`easy-os-servers/*/src/main.rs`（init/easyfs/virtio_*/wayland_*/consoleserver/timerserver/vmm_rs/easyemu_vmm_rs）
- 声明式配置：`manifest/src/lib.rs` + `idl/`（IDL→RPC 生成器）
- 编排（宿主机侧）：`easy-vm/`（`microvm/_lib/hypervisor.py` 直连 easy-hypervisor；38 guests；ghcr）
