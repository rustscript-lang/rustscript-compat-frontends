# ES5 计划矩阵对账：eval / Function / load / setTimeout / clearTimeout（2026-12-26）

对象计划：`.hermes/plans/2026-10-16_084508-es5-frontend-only.md`（6598 行）。
对账基线：集成分支 `integration/es5-api-20261219` HEAD `2378104d65de5f51bacf0b6801520e0c15c299f0`；
本分支 `subagent/es5-plan-reconcile-20261226`。

本轮只改 5 个已交付的矩阵行 + 3 条由这些行直接派生的计数行 + 1 条汇总段。
每一行都保留原记录，只在末列追加 `2026-12-26 对账（旧→新）` 说明，不改写历史。
其余 D 行（含与本轮无关的已接受差异）一律未动。

## 1. 旧 → 新标签

| 行（原行号） | 旧标签 | 新标签 | 依据（行内已引用） |
|---|---|---|---|
| `API:Function`（252） | M | 限定 P | `evidence/es5-function-load-runtime-design.md`；`evidence/es5-own-this-design.md`；HEAD `2378104` 回执 |
| `API:eval`（1245） | M | 限定 P | `evidence/es5-eval-metadata-20261223/SUMMARY.md`；`evidence/es5-compat-eval-fragment-integration.md`；`evidence/es5-core-eval-seam-design.md`；HEAD `2378104` 回执 |
| `API:load`（1207） | D | 限定 P | `evidence/es5-function-load-runtime-design.md` §3.2/§3.4/§3.5/§3.6；HEAD `2378104` 回执 |
| `API:setTimeout`（1208） | D | 限定 P | `evidence/es5-timer-20261223/SUMMARY.md`；`0f1ec55` 回执 |
| `API:clearTimeout`（1209） | D | 限定 P | `evidence/es5-timer-20261223/SUMMARY.md`；`0f1ec55` 回执 |

派生计数行（不是新增验收，只是让局部重数与行标签一致）：

| 行（原行号） | 旧 | 新 |
|---|---|---|
| `#### Function` 头（235） | `共 8 条；P=7；M=1` | `共 8 条；P=8（其中 1 条为限定 P）；M=0` |
| `#### 环境接口` 头（1197） | `共 9 条；D=9` | `共 9 条；P=3（限定）；D=6` |
| `#### 动态执行` 头（1241） | `共 1 条；M=1` | `共 1 条；P=1（限定）` |
| `#### 当前汇总`（48） | `P204/D26/K1/M7`、`P204/D25/K1/M7`、`环境9条均D，核心228条为P204、D16、K1、M7` | 见 §2 |

## 2. 计数算式（按实际行重算，非补数）

重算方式：按表行解析 200 条 `API:` 与 38 条 `LANG:`/`EXT:` 的状态单元，`限定 P` 计入 P；
“额外跟踪行”指 `API:Object.prototype.valueOf`（第 223 行，D），它计入 238 唯一 ID 但不计入固定 Micro 对照集与核心 228 条。

| 视图 | 旧 | 新 | 校验 |
|---|---|---|---|
| 表内 238 唯一 ID（200 API + 38 LANG/EXT） | P204 / D26 / K1 / M7 | **P209 / D23 / K1 / M5** | 209+23+1+5 = 238 |
| 固定 Micro 对照集 237 条（199 API + 38） | P204 / D25 / K1 / M7 | **P209 / D22 / K1 / M5** | 209+22+1+5 = 237 |
| 环境 9 条 | D9 | **P3 / D6** | 3+6 = 9 |
| 核心 228 条 | P204 / D16 / K1 / M7 | **P206 / D16 / K1 / M5** | 206+16+1+5 = 228 |

变化来源：`API:eval`、`API:Function` 由 M 晋 P（M −2、P +2）；`API:load`、`API:setTimeout`、
`API:clearTimeout` 由 D 晋 P（D −3、P +3）。核心 D 不变（16），因为三条 D 行都在环境组；
核心 M 由 7 降至 5，核心 P 由 204 升至 206。没有新增行、没有改分母。

## 3. 限定 P 的公开子域与保留差异（与行内文字一致）

**`API:Function`（CEW-53/54）**：Compat JS 入口的 `Function(...)` 与 `new Function(...)`。
形状/元数/自有 `prototype` 行/`constructor` 与 identity、全局域取值、`this` 身份传递
（`Function("return this").call(42)` 为 `42`）、构造语法可捕获 `SyntaxError`、体内 throw 原样可捕获。
未覆盖：`Function` 不是 Core 可调用值；`new f()` 于构造出来的函数仍是可捕获 `TypeError`（pinned 会构造）；
Array/Function/RegExp 实参的 ToString 得 `[object Object]`（R9）；`Object.keys` 无枚举属性断言（R6）；
fragment 256 条/1 MiB/嵌套深度 8 只以类型化错误收口（R2/R3）；`arguments` 沿用既有受限读写。

**`API:eval`（CEW-1/17/30/23）**：只覆盖间接 `(1,eval)(src)`，同 realm/program 的 fragment 重入；
非 String 实参原样返回、`eval()` 为 `undefined`；编译失败/超预算/超 4096 描述上限为 realm 错误；
体内 throw 保原值。直接 `eval(...)` 仍是解析期拒绝
（`JavaScript ES5 SyntaxError: direct eval is not supported. Use (1,eval) instead for indirect`，
`src/javascript/admission.rs:1051`）；非严格函数内无限定 `eval` 观察仍被拒（`src/javascript/reference.rs:1885`）；
`instanceof` 未实现，pinned 的 `eval instanceof Function === false` 无引擎内证人。

**`API:load`（CEW-53）**：Compat JS 入口、`compat_eval::load_file`、自实现管理域 ToString 取路径；
fatal/ToString/BOM/undefined/throw/nested 语义按 pinned。保留差异：文件内 `var x` 恒为 fragment 局部并遮蔽外层（R4）；
未声明名赋值为 fatal 编译拒绝而非可捕获 `ReferenceError`（R4b）；`load("/etc")` 故意不复现 pinned 崩溃（§3.7）；
无沙箱；BOM 拒绝仅此路径（R10）；编译失败措辞只对齐形状（R11）。

**`API:setTimeout` / `API:clearTimeout`（CEW-13/27）**：Compat timer 路由 + 自建后端；
`ES5_TIMER_SLOTS = 16`（`src/runtime/timer.rs:109`），第 17 个活跃注册为 fatal `too many timers`；
延时 ToInt32（`valueOf` 优先）、Halt 后按 `(due,id)` 单次 drain、回调 `this` 为 null；
`TIMER_PIN_ENTRIES = 17` 保活跨 GC；`clearTimeout` 一律 `undefined`、静默，有符号 ToInt32，真实释放才丢槽 pin。
未覆盖：timer 函数值非一等值；只有 Compat timer 路由装后端（普通 JS/TS/默认 CLI 无）；
单次 drain 不是通用事件循环；timer 与 eval 家族同源被拒。

## 4. 回执引用（均为已交付、已独审的既有记录）

- HEAD `2378104`：`javascript_es5_eval_runtime_tests` 14 passed / 0 ignored；
  `javascript_es5_load_route_tests` 14 passed / 0 ignored；
  `javascript_es5_function_runtime_tests` 14 passed / 0 ignored（17446s）；
  `javascript_es5_own_this_tests` 16 passed / 0 ignored（3490s）。Grok 每项独审 PASS。
- `0f1ec55`：`javascript_es5_timer_tests` 18 passed / 0 failed / 2 ignored（1638.64s）；
  `evidence/es5-timer-20261223/SUMMARY.md` 记录二条 ignored 为 CLI 二进制路由与 pinned `MQJS` 对照。
- 本轮为纯文档对账：未执行 cargo、未新增任何运行结论；行内数字全部来自上述既有回执。

## 5. 未改动

`API:Object.keys`、`API:globalThis`、`API:print`、`API:console*`、`API:performance*`、`API:gc`
及其余 D/M 行标签不变；`Object.prototype.valueOf` 仍为额外 ES5.1 跟踪 D 行；
`Function.prototype` 键序、`typeof Function.prototype` 等 metadata 差异仍留在
`evidence/es5-eval-metadata-20261223/SUMMARY.md` 的 Gaps 段，不带入本轮 P 判定。

## 6. 追加（2026-12-26）：`API:Date.now` M→限定 P

此条在 `d121f02` 合入后补测，不属于上文五行：

- 实测：`cargo test --test javascript_es5_date_now_tests --offline --locked
  -- --test-threads=4` → **16 passed / 0 failed / 0 ignored**，4057.81s，RC=0；
  日志 `tmp/es5-date-now-20261226/date-now.log`。
- 覆盖：真实 `SystemTime` 壁钟（`a>1e12` 且后续调用不减，无固定值）、
  `Date.now.length===0`/`name==='now'`、额外实参、`.call`/`.apply`、遮蔽不选中
  host、未提及的源不要求 clock catalog、`Date(0)` 共存、length/name/枚举/删除/
  共享 `Date.prototype`/访问器接收者判别。
- 未覆盖：`Date` 构造函数解析、`getTime`/`toISOString` 等日历方法、时区、亚毫秒、
  clock 故障通道（host 不可失败）、动态键/别名观测。
- 计数：P209→210，M5→4；核心 P206→207、M5→4；双视图总数 238/237 不变，
  `209+23+1+5=238` → `210+23+1+4=238`；`209+22+1+5=237` → `210+22+1+4=237`。
- 实现锚点：`src/javascript/date_clock.rs`、`lowerer.rs:9405-9417`、dispatch 码 371、
  `prelude/values.rs:1145`。

## 7. 追加（2026-12-26）：`LANG:closures` M→限定 P

- 实测：`cargo test --test javascript_es5_closure_capture_tests --offline
  --locked -- --test-threads=4` → **12 passed / 0 failed / 0 ignored**，
  1197.87s，RC=0；日志 `tmp/es5-closures-20261226/closures.log`。
- 覆盖：script `var` 捕获、计数器闭包改外层、循环 `var` 共享绑定（3/3/3）、
  `for(let)` 编译拒绝、传递嵌套捕获、兄弟闭包共享、内写外见、形参捕获、
  未初始化捕获 `typeof`、提升函数捕获后声明、多层嵌套复合赋值、
  非捕获程序不生成 env helper。
- 未覆盖：强制 GC 跨代后捕获 cell 的独立断言、与固定 Micro 逐例本轮重放、
  `arguments`/direct eval 的 enclosing 捕获、普通 TS 对等。
- 计数：P211→212，M3→2；核心 P208→209、M3→2；
  `211+23+1+3=238` → `212+23+1+2=238`；`211+22+1+3=237` → `212+22+1+2=237`。
