# M1 — 真 VFS（路径 + 目录 + 读）+ init 按路径从 VFS 加载服务

> 目标：把"服务 = manifest 内嵌 ELF 字节"升级成"服务 = 文件系统里的一个路径"。
> 纯 ring-3 改动（`easyfs_rs` + `init_rs` + `manifest` + 一个生成磁盘的脚本），
> **不碰内核 / VMM / hypervisor**。这是 spawn-by-path、兼容层 `open`、容器镜像三者共同的入口。

## 为什么是这一步
见 `userland-roadmap.md` §3.1 / §5。VFS 是所有下游（进程管理、兼容层、镜像层）的前置，
且今天就能用现成的 `cat`+`spawn` 拼出来。

---

## 现状约束（读代码得到的硬事实）

1. **`spawn(ptr,len)` 吃调用者内存里的一段 ELF 字节**（`sched::spawn` → `user::build`）。
   所以"从 fs 加载"= 把文件字节搬进调用者内存，再 `spawn`。
2. **fs server 与 blk driver 共用同一个数据页**（`spawn_blkdriver` 返回 `dpage`，
   fs server 拿 `SharedPage#0`=这一页）。一页 = 4 KiB = 8×512B slot。
3. **blk 协议每次只读一个扇区**：`word = sector*8+slot`，512B 进 `slot*512`；
   slot 0..7 都在同一页。fs 的 `cat` 目前只 `drv_read(ent.data_sector, 0)` 读**一块 512B**。
4. **用户 ELF 未 strip 时 ~738 KB**（`--image-base=0x8000000000` + debug_info 巨大），
   **strip 后 ~1–2 KB**（hello = 1176B = 2 扇区）。→ ELF 必须 strip 才能装进页/盘约束。
5. `manifest::parse` 每项带 `elf_len + elf bytes`；init 拿到的是 `&[u8]` ELF 切片。
6. **`spawn` 不传 argv/env**（iretq 只设 RIP/RSP），所以"服务从路径加载"只能解决 *镜像来源*，
   启动参数要等 M3 的"启动通道"。

---

## M1 的协议与数据设计

> 注：本节记录 M1 当时的演进（v1→v2）。**当前唯一磁盘格式是 `EASYFS03`（v3）**：
> 表项 `name[48]@0 / data_sector@48 / length@56`（length bit63 = 目录位），表可跨扇区、
> 支持目录与写。easyfs 已**只接受 v3**，不再保留 v1/v2 读兼容；下述 v1/v2 内容为历史记录。

### A. easyfs v2 磁盘布局（向后兼容 v1）
沿用 v1 的超级块（`EASYFS01` + count + 64B 表项），但：
- 名字字段允许**带路径**（`/bin/hello`），目录就体现在名字里的 `/`。
- 抹掉"最多 8 文件"的隐含限制：`MAX_FILES` 提到 64（表项仍 64B，一扇区放 8 项 → 表可跨扇区）。
- 不变：`name[32]`、`data_sector@32`、`length@40`。

### B. fs IPC 协议 v2（在 ep50/51 上，向后兼容旧请求号）
新增"按路径、按块"读，解决"文件 > 4KB"：
```
req == -10 (PATH_OPEN):  共享页 page[0..len]=path(UTF-8, NUL 结尾)，
                         reply = (length<<16 | token)  // token 标识打开的条目
req == -11 (READ_CHUNK): token 在 page[8]，块号在 page[16]；
                         reply = 本块字节数；page[2048..2048+n]=该块数据
req == -2  (LS): 保持不变，但支持 ls("/dir") 过滤前缀
req == -3  (MOUNT): 不变
req == -1  (STOP): 不变
req >= 0   (CAT): 保留旧的按序号 cat（不破坏现有 client/自测）
```
- **块大小 = 一个扇区 512B**（受 blk 单扇区限制）；一路读到 length 为止。
- page 布局：`[0..256)` 参数区（path/token/块号），`[2048..)` 数据区（还剩 2KB，够一个 512B 块 + 余量）。
  用 2048 偏移是为了和旧的 `NAME_OFF=1024` 错开。

> 注：真正的"open 返回能力句柄"是 M2。M1 用 `token`（服务端表下标）先跑通路径语义，
> 但协议字段按 handle 的最终形状预留（token 就是未来 handle 的低位）。

### C. 剥离 sticky：**新 target `cat` 客户端 = init 的加载器逻辑**
init 里加一个 `load_from_fs(path) -> &[u8]`：
1. 向 fs 发 `PATH_OPEN(path)` 拿 `length`；
2. 在 init 自己的堆里开一块 `length` 字节的缓冲（stdcompat Bump 已有）；
3. 循环 `READ_CHUNK(token, blk)`，把每块拷进缓冲；
4. 返回缓冲切片 → `spawn(slice)`。

### D. manifest 增加"路径服务"编码
在不破坏现有格式的前提下，复用 `elf_len` 字段：约定 **`elf_len == PATH_MARKER (u64::MAX)`**
时，紧随其后的 `name` 就是路径，`elf` 切片为空。init 见 marker 就走 `load_from_fs(name)`。
（这样同一解析器既支持"内嵌 ELF"也支持"路径"，老 manifest 不变。）

---

## 改动清单（文件级）

1. **`easyfs_rs/src/main.rs`**（servers 仓库，随 build.sh 克隆）
   - `MAX_FILES` 8→64；表解析支持跨扇区（superblock 扇区 0 只放前 8 项，其余项在扇区 0+? ——
     简化：仍要求表 ≤ 一扇区 = 8 项→**改成表项 48B，一扇区放 10**，或**表起点固定、按需读后续扇区**）。
     决定：**表项保持 64B，但 count 上限=8 不变；用"多级目录名"而不是多文件数**来演示目录，
     另用一个更大的 `/srv` 例子证明路径解析。→ 实际上 M1 只需"按路径找到条目"，文件数不是瓶颈，
     先把 PATH_OPEN/READ_CHUNK 做出来，文件数上限维持 8 不阻塞 demo。
   - 新增 `PATH_OPEN`（-10）、`READ_CHUNK`（-11）分支；保留 -2/-3/-1 和 req>=0。
2. **`init_rs/src/main.rs`**
   - 加 `load_from_fs(path)`（PATH_OPEN + 循环 READ_CHUNK）；
   - 在 `parse()` 回调里：若 `svc.elf` 为空且 name 以 `/` 开头 → `load_from_fs(name)` 再 `spawn`。
3. **`manifest/src/lib.rs`**
   - `Builder::add_path(name)` 写 `elf_len = u64::MAX`；`parse` 识别 marker → `elf` 为空切片 + `is_path=true`。
4. **磁盘生成脚本**（`easy-os-userland/tools/mkfs.py` 或复用内核 `testprog/mkdisk.py`）
   - 生成含 `/bin/hello`（stripped ELF 字节）、`/srv/x` 的镜像。
5. **`docs/userland-roadmap.md`** 的 M1 段补"已完成/验收"。

> servers 仓库是独立仓（build.sh 克隆到 `build/deps`）。改动要落到 `easydev-org/easy-os-servers`。
> 本仓库（userland）只放 `manifest/`、`idl/`、`docs/`、`tools/`。所以：
> - `manifest/` 改动 → 本仓库直接改；
> - `easyfs_rs` / `init_rs` 改动 → 需要改 `build/deps/easy-os-servers`（本地验证）+ 同步到其仓库。

---

## 验收 demo（可当场跑）
- 盘上有 `/bin/hello`（stripped）。
- manifest 声明服务 `name="/bin/hello", elf_len=MARKER`。
- 开机 → init `PATH_OPEN("/bin/hello")` → `READ_CHUNK`×2 → `spawn` → hello 打印 `HELLO` 并退出。
- 证据：串口出现 hello 的输出来自**从磁盘加载的 ELF**，而非 manifest 内嵌。

## 分步执行顺序（务实）
1. 本仓库：`manifest` 加 `add_path`/marker 解析 + 单测（host `cargo test`）。
2. `tools/mkfs.py`：造一个含 stripped `/bin/hello` 的 easyfs 镜像 + 单测（解析回来）。
3. servers/easyfs_rs：加 `PATH_OPEN` + `READ_CHUNK`（本地 `build/deps` 改，验证协议）。
4. servers/init_rs：加 `load_from_fs` + marker 分支。
5. 拼一个自测 boot：spawn fs server + init，跑 `/bin/hello`，看串口。
6. 文档更新 + 提交（userland 仓库 commit manifest/tools/docs；servers 仓库 commit fs/init）。

---

## M2 进度：写支持 + fd 语义（已完成）

在 M1 的读路径之上加了 fd 写路径（easyfs v2，servers 仓库）：

- **协议**：`OPEN(-12)` = path + flags(bit0=create, bit1=truncate) → `handle=(len<<16)|token`；
  `WRITE_CHUNK(-13)` = handle + chunk → 写一个 512B 扇区、扩展长度、持久化表。
  handle 就是表内 token（fd 的微内核版；每-fd 独立状态留给后续）。
- **落盘**：`drv_write` 走 ring-3 blk 的写路径；`flush_table` 把整表写回 sector0；
  `high_water` 把新文件放在最后一个已用数据扇区之后。
- **约束**：表项上限 7 个（保证整表在一扇区内，持久化=单次读改写，最简正确）。
- **页布局**（关键，避免互相覆盖）：blk 暂存 [0..512] / 读 staging [512..] /
  path [1024] / 参数 [1280..] / 写 payload [1536..]。
- **验证（kernel 自测 M2-VFS）**：client OPEN(create) `/tmp/m2` → WRITE 512B 图案 →
  PATH_OPEN 校验长度 → READ_CHUNK 逐字节比对一致 → 打 `M2_OK(0xDE20)`；后续 M21 的
  `ls /disk` 里出现 `/tmp/m2`，证明文件真落盘持久化。

提交：servers `2bcfbd9`、kernel `2ae1790`。
