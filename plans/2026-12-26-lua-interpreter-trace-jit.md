# Lua 解释器与 Trace JIT 性能优化 Implementation Plan

> **For Hermes:** 获得实施授权后按 `subagent-driven-development` 分任务执行；主研究使用 GPT-6.3-Astra，独立子任务使用 GPT-6.2-Sol。当前为计划稿。

**Goal:** 降低真实 Lua 记录处理的 CPU 成本，消除 JIT 在短循环上的额外负担，并用独立指标证明每项收益。

**Architecture:** Compat 负责 Lua 排序和动态值语义，Core 负责解释器分发、资源契约、trace 记录及原生执行。先固定测量方法，再分开优化解释器与 JIT；源码编译独立计时。每项先在原始基线单独验证，再做组合对照。

**Tech Stack:** Rust 1.99.1、pd-vm、Lua strict frontend、Cranelift、LuaJIT 2.1、Linux perf 或 1 ms SIGPROF 采样。

**Spec:** 依据 CHJ-129 的 `Lua-CPU-profile.md` 与 `Lua-CPU-evidence.zip`。原始目录 `/mnt/TEMP/workspace/rustscript-lua/tmp/lua52-profile-e6f0389-dec26/`；如临时目录已回收，使用随报告交付的同名压缩包。包内包含输入、采样分布、计时和 JIT dump，重测驱动需要按下文建立。

## 1. 基线、范围与执行顺序

- Compat：`rustscript-lang/rustscript-compat-frontends`，`e6f038920995cf182cd3604c4263f197540a0330`。下文 `Compat/` 以该仓库根目录为起点。
- Core：`rustscript-lang/rustscript`，`11c9ee908a29365bd02573311f56e9308eb7dbe6`。下文 `Core/` 以该仓库根目录为起点。只读查看 Cargo 缓存，开发使用独立工作树。Core 候选先在隔离构建中验证；正式更新 Compat 的依赖版本需单独批准。
- 顺序：**M0 → I1 与 J1 可并行 → J2 → J3**。I2 在 I1 后重新采样再决定是否实施。C1 独立调查。最后做 M1 组合验收。首次交付边界为 M0、I1、J1、J2 和对应的 M1 对照；其余任务按证据推进。
- 不扩展 Lua 方言、不改变 VMBC 格式或公开宿主 ABI，不放宽资源、GC、类型或所有权校验。Penlight 模块预算 176、短字节码 256 槽、资源表容量 1024 分别跟踪，不与 JIT 的 64 槽收益判定混用。

### 历史实测（用于定位，时限以同机重测为准）

原始 release 数据为固定 CPU、4 轮交替运行的进程 CPU 时间中位数。每项使用新 VM；执行时间包括当次原生编译，不含源码编译、VM 创建与宿主绑定。

- `aggregate/run.lua`：200 条记录，构造 → 用户比较器排序 → 字符串分组。返回 `313856`。真关 JIT 3.529 s，默认 3.385 s，编译 1.171 s。默认档在构造循环触发宽帧拒绝，原生执行 0 次；两组执行范围重叠。
- `nosort/run.lua`：同一输入去掉排序，返回 `313853`。真关 0.258 s，默认 3.104 s，编译 0.927 s。默认生成 385 条 trace。脚本形态和局部槽数也发生变化，两个脚本的耗时差只用于估计排序相关影响。
- `arith/run.lua`：一万轮浮点与分支，返回 `65375500.5`。真关 0.971 s，默认 5.872 s，编译 0.131 s。原生执行与退出均为 805,981 次，原生循环回跳为零。复用 VM 的后四次无新增原生编译，默认仍为 6.380 s，真关 1.393 s。
- `half/run.lua`：100 条完整记录，返回 `148180`。`count/run.lua` 仅统计比较次数；当前 Compat 10,638，LuaJIT 1,558。比较次数是诊断指标，算法变化后允许不同。

## 2. M0：建立可信对照（所有任务的前置条件）

**文件：**参考 `Compat/src/bin/pd-vm-compat-run.rs:197–283,298–347`、`Compat/tests/lua_frame_reuse_safety.rs:32–85`。拟新增 `Compat/tests/lua_cpu_profile.rs` 和 `Compat/tests/fixtures/lua-cpu-profile/{aggregate,nosort,arith,half,count}/run.lua`。每个入口独占目录，避免模块扫描引入其他脚本。计时驱动做成显式运行的 release 测试，不让日常测试承担计时成本。

- [ ] 先写 `profile_modes_and_results`：对每份输入分别检查结果、执行状态和计数。加入反例：高热阈值即使执行了零次原生代码，也必须与真关档分开。先验证混用这两档会触发断言。
- [ ] 编译同一输入一次，复用 `Program`，按生产路径绑定同一批 Lua imports 和 schema。每次新建 VM，配置如下。默认档运行前后都读取 `enabled`，记录首个拒绝原因、活动帧槽数和原生执行次数。不要为了获得某个结论调整阈值。

```rust
let off = vm::JitConfig { enabled: false, ..Default::default() };
let default = vm::JitConfig::default();
let observe = vm::JitConfig { hot_loop_threshold: 100_000_000, ..default };
```

- [ ] 单独记录源码编译、VM 创建与绑定、首次执行、复用执行。用 `reset_for_reuse()` 重用同一 VM；每轮分别看 attempts、trace 数和原生编译时间增量。连续两轮无新增才开始采集预热数据，测量批次中再次增加则整批标记为自适应阶段，保留全部原始记录。最多预热 10 轮，仍有新增则不报预热成绩。
- [ ] 分开运行计时、CPU profile、JIT dump、比较器计数。先试 `perf stat -e task-clock true`；受限时沿用 `ITIMER_PROF` 每 1 ms 采样，阶段结束后解析指令地址。核对采样数乘间隔与阶段 CPU 时间，覆盖率偏差超过 10% 或计时器出现告警时废弃该份热点分布。保留未解析样本。归因到具体调用点需调用栈或单变量对照，单凭符号名不分摊 libc 时间。
- [ ] 冻结输入目录、工具链、两仓提交、构建参数和分配的 CPU。先做同版 A/A，再做 A/B。每个任务只变一个因素；基线与候选各预跑一次，至少 4 对 AB/BA 交替计时，记录每次 CPU、墙钟、峰值 RSS、退出码和结果。LuaJIT 使用同一 N 和顺序，允许重复整批以提高计时分辨率。禁用跨规模排序耗时外推。

**执行入口**（仅为后续命令；从对应仓库已分配的工作树运行，`$TARGET` 与 `$TMPDIR` 取该次分配值；`$INPUT` 指向保全的输入根目录）：

```bash
CARGO_HOME=/mnt/TEMP/cargo CARGO_TARGET_DIR="$TARGET" cargo build --release --offline --locked --bin pd-vm-compat-run
CARGO_HOME=/mnt/TEMP/cargo CARGO_TARGET_DIR="$TARGET" cargo test --release --offline --locked --test lua_cpu_profile -- profile_modes_and_results --exact
CARGO_HOME=/mnt/TEMP/cargo CARGO_TARGET_DIR="$TARGET" cargo test --release --offline --locked --test lua_cpu_profile -- profile_cpu_matrix --ignored --exact --nocapture --test-threads=1
"$TARGET/release/pd-vm-compat-run" --jit-dump --jit-dump-no-code "$INPUT/aggregate/run.lua"
"$TARGET/release/pd-vm-compat-run" --jit-hot-loop 100000000 --jit-dump --jit-dump-no-code "$INPUT/aggregate/run.lua"
```

**通过条件：**两个新增选择器各执行一个测试；基线输出与历史校验值逐项一致，真关档原生执行为零，默认档按实际路径分类。对 A/A 每组取配对 CPU 比值偏离 1 的最大绝对值，记为噪声带 ε；若 ε 超过 10%，更换空闲时段或 CPU 重测，不用宽噪声带放行候选。

## 3. 非 JIT 路线：先减少工作量，再降低每次操作成本

### I1 · P0：替换大表插入排序

**文件：**`Compat/src/frontends/lua/execute.rs:6448–6746`，测试放在 `Compat/tests/lua_stdlib_production.rs`、`Compat/tests/lua_feature_exit_production.rs`。

- [ ] 先把 `count` 放进测试，增加 100、200、400 条输入，包含原顺序、正序、逆序、大量重复键。先用旧版确认 200 条原输入超过拟议的 4,000 次比较预算。直接校验所有记录的排列、相邻顺序及记录身份，不只看总和。
- [ ] 对齐现有 Lua 比较语义：默认比较和显式 `nil` 使用 `__lt`，自定义比较器保留 Lua 真值、闭包状态、错误对象身份、重入和正常清理。覆盖空表、单元素、相等键、无效比较器、回调中抛错和 GC。相同键不强制另一种排序顺序。若现有契约依赖比较调用次序或异常后的表状态，先界定兼容边界。
- [ ] 首选迭代式堆排序评估大表路径，原地交换，最坏比较次数 O(n log n)，无需额外 Lua 表或递归帧。小表保留插入排序的前提是小规模数据证明收益；阈值只由尺寸决定。复用现有取值、调用、错误传播与写屏障，避免持有堆借用跨越 guest 回调。同步记录生成的槽位和 VMBC 大小。
- [ ] 通过后复测完整、去排序、100 条和逆序负载。200 条原输入目标不超过 4,000 次比较，完整脚本真关档 CPU 比原始基线至少下降 25%；有序小表过度退化则收窄候选。两项均为拟议验收值，不代表已有收益。

```bash
CARGO_HOME=/mnt/TEMP/cargo CARGO_TARGET_DIR="$TARGET" cargo test --offline --locked --test lua_stdlib_production -- table_sort
CARGO_HOME=/mnt/TEMP/cargo CARGO_TARGET_DIR="$TARGET" cargo test --offline --locked --test lua_feature_exit_production -- obs5_default_table_sort_lt_sentinel_identity_matches_luajit_oracle --exact
```

### I2 · P1：核算宿主调用及资源管理的剩余成本

**文件：**`Compat/src/frontends/lua/host_owner.rs:611–732`、`Compat/src/frontends/lua/execute.rs`；Core 侧 `src/vm/host.rs:3462,4267`、`src/vm/resource/table.rs`。测试：`Compat/tests/lua_host_catalog.rs`、`Compat/tests/lua_gc_production.rs`、`Compat/tests/lua_frame_reuse_safety.rs`。

- [ ] I1 后再采样。基线完整负载中宿主调用相关独占样本 9.00%、资源检查 7.12%、可解析 malloc/free 7.20%。三类占比不代表可回收上限。
- [ ] 诊断版按 import 记录实际调用次数、临时分配字节、峰值活资源和错误路径；与无宿主调用的 Core 紧循环、去排序和算术对照。禁止用反汇编静态 call 数估算一次宿主调用耗时。
- [ ] 仅当重复元数据构造已被栈或计数证实时，优先把不可变 schema 或类型键准备移到绑定阶段。每个候选只改变一项；不缓存可失效的资源句柄，不删除代次、归属、关闭、异常和写屏障检查。
- [ ] 先补跨 VM、旧句柄、重绑定、双重关闭、回调抛错和 reset 测试，再实施。目标是分配计数与目标 CPU 同向下降。若收益只出现在插桩版，停止该候选。

## 4. JIT 路线：分别处理入口、退出与机器码收益

### J1 · P0：普通退出只读元数据

**文件：**`Core/src/vm/jit/runtime.rs:1058–1074`、`Core/src/vm/jit/trace.rs:476–477`，测试 `Core/tests/jit/jit_tests.rs`。

- [ ] 先对普通 `STATUS_TRACE_EXIT` 增加测试专用复制计数，区分初次编译、诊断快照、错误输出与普通退出。确认旧版普通退出只为判断 `callable_boundary` 也会复制整条 trace。覆盖缺失 ID、空操作序列、普通操作、真实 callable 边界及指令失败提前返回。
- [ ] 在 trace engine 内新增只读谓词 `trace_ends_at_callable_boundary(&self, trace_id: usize) -> bool`，借用最后一项完成比较。仅替换这一处读取；保留原来的封禁、状态恢复、链接和错误处理顺序。其他 `trace_clone` 调用逐处取证。
- [ ] 验收：普通退出判断发生的整条复制次数为零；同输入的结果、trace 形态、退出、回跳和链接行为保持一致。复测算术热态 CPU 与分配；单独报告收益，避免把 8.13% 的 SSA 克隆样本全归给这个调用点。

### J2 · P0：按需扫描局部槽

**文件：**`Core/src/vm/mod.rs:1705–1736,3394–3417`、`Core/src/vm/jit/trace.rs:427–473,1101–1136`、`Core/src/vm/jit/runtime.rs`。

- [ ] 先写入口矩阵：非循环冷指令、阈值前后、已封禁入口、同 IP 不同栈深度、同原型不同捕获、已编译且含 callable guard 的后继入口。为构造类型向量和原型向量分别计数。
- [ ] 默认先按 `(frame_key, ip, stack_depth)` 查询候选。保留已编译后继入口优先级；确需核对 guard 或开始记录时才构造所需局部信息。每次观察只更新一次热度。禁止把“非循环头”直接当成“没有可执行 trace”。
- [ ] 验收：无候选且未到记录阈值时局部向量构造次数为零。高阈值完整负载重测 `active_local_callable_prototypes`，基线 51.86% 仅作诊断。另测默认和真关档、闭包捕获、重入、封禁及 reset，防止只改善高阈值对照。

### J3 · P1：控制短 trace 反复退出与冷编译

**文件：**`Core/src/vm/jit/recorder.rs:1981–2092`、`Core/src/vm/jit/trace.rs:745–860`、`Core/src/vm/jit/runtime.rs:924–1180`，核对 `Core/src/vm/host.rs:4807–4821` 与 `Compat/src/frontends/lua/host_owner.rs:619,678,727`。

- [ ] 在 J1、J2 后重新聚合执行次数加权的终止类型、末尾调用、每次入口的有效操作、原生循环回跳、稀疏恢复和新增编译时间。分开报告 `arith` 的频繁退出与 `nosort` 的首次编译成本。
- [ ] 建立负对照：调用密集、无原生循环进展的程序；正对照：有原生回跳的标量循环、能留在 trace 内的非让出静态宿主调用、有效 region 和直接链接。区分根帧与原型 0。先验证旧版负对照的重复退出。
- [ ] 优先评估按入口记录连续低收益退出，只对反复没有有效进展的入口限频；有回跳或有效区域进展时清除计数。避免全局禁用或仅凭操作名封禁。首轮若显示大量一次性编译未摊销，再独立评估准入策略。
- [ ] 拟议目标：算术默认档每轮原生退出数下降至少 80%，且热态 CPU 实际改善；正对照保有原生执行与回跳。回退解释器带来的改善标记为“减少 JIT 损失”，只有实际执行机器码并快于真关档时才计为原生加速。
- [ ] 如果仍受宿主边界主导，再单独审计适配器。只有满足静态参数、不可让出、返回值及资源契约的调用才可考虑现有原生通路。不得直接把 `register_exact_owned` 改标为无副作用或不可让出。

### J4 · 条件研究：宽帧准入

**文件：**`Core/src/vm/jit/recorder.rs:19–21,1151–1156`、`Core/src/vm/jit/trace.rs:1036–1042,1869`。

- [ ] 先保留当前 64 槽策略。对 63、64、65、82 槽及同一 VM 内宽窄函数混合的程序，核对拒绝点、后续观察次数、窄帧原生执行、编译时间与代码体积。
- [ ] 只有 J2、J3 已通过且存在被误伤的可获益窄帧，才比较“按帧拒绝”和全 VM 关闭。宽帧不得重复扫描或持续重试；既有全局关闭行为若需改变，先批准策略变更并更新对应测试。单独提高阈值不作为交付。

**Core 关键回归命令**（在 Core 工作树内运行；下列选择器每项应恰好通过一个测试）：

```bash
for name in \
  trace_jit_supports_host_call_loops_with_branch_exit_traces \
  trace_jit_keeps_non_yielding_static_args_calls_inside_loop_trace \
  trace_jit_sparse_exit_preserves_clean_scalar_and_heap_locals \
  trace_jit_sparse_heap_exit_transfers_ownership_across_reuse \
  trace_jit_side_link_respects_callable_frame_and_interrupt_boundaries \
  trace_jit_region_progress_prevents_callable_frame_backoff
do
  CARGO_HOME=/mnt/TEMP/cargo CARGO_TARGET_DIR="$TARGET" cargo test --release --offline --locked --test jit_tests -- "jit_tests::$name" --exact || exit 1
done
```

## 5. C1：源码编译单独调查

**文件：**`Core/src/compiler/lifetime/availability.rs`、`Core/src/compiler/typing/context.rs`、`Core/src/compiler/typing/state.rs`、`Compat/src/frontends/lua/execute.rs`。

- [ ] 用固定记录脚本以及一至三层表循环分别采样源码编译。记录降级后的语句数、局部槽数、数据流分析迭代数、状态复制次数及字节。超时记录到达阶段和时间下界。
- [ ] 将 `FlowState`、类型状态和集合复制作为待验证假设。若数据流状态复制占主导，才设计局部复用；若成本来自生成的程序规模，转向 Compat 侧核查。每次只改变一种机制。
- [ ] 验收：对纯分析改动，比较同输入的 VMBC、错误位置、生命周期和返回结果；出现字节变化时说明原因并复核。源码编译收益与 JIT 机器码编译收益单列。

## 6. M1：组合验收与回退

- [ ] 保留四个组合：基线、仅 Compat、仅 Core、两者合并。每个组合重放 M0 的真关、默认、高阈值诊断及复用模式。每次重新核对槽数、拒绝原因和原生执行，防止排序改变槽数后混淆两条路线。
- [ ] 每项新增测试先在基线上观察预期失败，候选上通过后执行对应现有测试。执行 `cargo test --offline --locked --test lua_frame_reuse_safety`（使用同一分配环境），检查 fuel=1、递归、闭包重入、GC 和 VMBC 往返。零测试、校验值不符、采样覆盖不足或构建来源不明的记录均不得进入结论。
- [ ] 记录配对 CPU 比值中位数、范围、顺序分组与绝对时间。目标收益须超过 ε，且 AB 与 BA 方向一致；非目标负载若退化超过 ε，换 CPU 复核。结果冲突则标记待复测，不选择性删除样本。资源正确性、错误传播、原生正对照任一失败即撤回该独立候选。
- [ ] 每个可独立验收的范围保留单独变更和回退路径，写清仓库、提交、测试命令与结果。交付解释器、JIT、编译期三份结论和可重放输入。新增 Core 依赖、公开契约变化、扩容和发布分别审批。

**验收判据：**优先看同一业务工作量是否更快、结果是否一致，再用采样和结构计数解释原因。不得把高阈值对照当成关闭 JIT，也不得把 0 次原生执行的默认档记为 JIT 加速。
