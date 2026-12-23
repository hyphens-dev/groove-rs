# AGENTS.md — Groove RS 项目协作规则

本文件定义 AI 助手（Agent）在本项目中必须遵守的工作流程。任何参与本项目的助手在动手前都应先阅读本文件与 [`需求文档.md`](需求文档.md)。

---

## 1. 需求先于代码

> **核心原则：不写没有需求编号的代码，不留没有代码对应的需求。**

1. 用户提出任何**新需求、新功能、界面调整、行为变更或修复**时，助手必须先用中文对其**润色与结构化**：
   - 澄清意图、边界与验收标准；
   - 判断它属于哪个功能域；
   - 拟定需求描述、状态与目标源码模块。
2. 润色结果必须**经用户确认**后，才能写入 [`需求文档.md`](需求文档.md) 并分配新的需求编号（R-xxx）。
   - 若用户未明确确认，助手应先展示润色后的需求草案并询问确认，再进入实现。
3. 实现完成后，必须同步更新需求文档中对应条目的**状态**与**对应功能/源码**列，并在「变更记录」追加一行。

## 2. 需求 ↔ 功能结构 清晰对应

1. [`需求文档.md`](需求文档.md) 是唯一需求基线，每条需求使用稳定编号 `R-xxx`，一旦分配不得复用。
2. 每条需求必须写明：
   - **编号**（R-xxx）
   - **需求**（一句话可验收的描述）
   - **状态**（已实现 / 骨架已就位 / 未实现（远期）/ 进行中）
   - **对应功能 / 源码**（功能名 + 具体文件/函数）
3. 文档末尾维护「需求编号 → 功能结构 → 源码」对照索引，新增功能域时同步扩展该索引。
4. 源码中的关键模块/函数在注释里应能对应回需求编号（例如 DSP 相关标注 `R-071`/`R-072`），便于双向追溯。
5. 用户对界面/行为的描述可能口语化；助手有责任把它翻译成结构化条目，但**不得擅自扩大范围**——不确定的部分列入"待确认"而非直接实现。

## 3. 修改完成后必须压缩打包

> **每次修改完成后，都必须对整个工程项目（源码 + 二进制 + 文档 + 资源）压缩打包。**

1. 触发时机：任何一次代码/文档/配置改动并经构建验证后，立即打包，不等用户再次提醒。
2. 打包前先确保：
   - `cargo check` 通过；
   - `cargo build --release` 成功，产出最新 `target/release/groove-rs`；
   - **交叉编译 Windows 二进制成功**：`cargo build --release --target x86_64-pc-windows-gnu`，产出 `target/x86_64-pc-windows-gnu/release/groove-rs.exe`（依赖 `mingw-w64` 与已安装的 `x86_64-pc-windows-gnu` target）；
   - 需要截图验证的 UI 改动，已在 Xvfb 中截图确认（截图存入项目根目录）。
3. 打包内容（**必须包含源码与双平台二进制**）：
   - 源码：`src/`、`Cargo.toml`、`Cargo.lock`、`rust-toolchain.toml`、`.cargo/`、`vendor/`
   - 二进制：`target/release/groove-rs`（Linux）+ `target/x86_64-pc-windows-gnu/release/groove-rs.exe`（Windows）
   - 文档：`README.md`、`需求文档.md`、`agents.md`、可行性评估报告
   - 资源：**项目自身截图 `screenshot-*.png`**（**不包含** `concept-*.jpeg`、`reference-*.png` 等参考/概念图）
   - 演示音乐：`/workspace/groove-demo-music`（如存在）
4. 打包命令（在项目父目录 `/workspace` 下执行）：
   ```bash
   cd /workspace
   tar czf groove-rs.tar.gz \
     groove-rs/src groove-rs/Cargo.toml groove-rs/Cargo.lock \
     groove-rs/rust-toolchain.toml groove-rs/.cargo groove-rs/vendor \
     groove-rs/target/release/groove-rs \
     groove-rs/target/x86_64-pc-windows-gnu/release/groove-rs.exe \
     groove-rs/README.md groove-rs/需求文档.md groove-rs/agents.md \
     groove-rs/screenshot-*.png \
     groove-demo-music
   ```
   - **命名固定为 `groove-rs.tar.gz`**，不加时间戳后缀；每次打包覆盖同名文件，保持命名一致。
   - 压缩包放在 `/workspace/` 下。
   - 排除项：`concept-*.jpeg`、`reference-*.png`（参考/概念图不随包交付）。
5. 打包完成后，在回复中明确告知压缩包路径与大小。

## 4. 构建与验证约束

1. 构建需要 nightly 工具链与 `RUSTC_BOOTSTRAP=1`，已通过 `rust-toolchain.toml` 与 `.cargo/config.toml` 固定，不要移除。
2. 内置 `vendor/gpui-pre-macros` 补丁用于替换上游 `trim_prefix`，不要删除 `vendor/` 或修改该补丁，除非需求明确要求且已验证。
3. UI 验证使用 Xvfb（`:99`）+ `xdotool` + `import`；无窗口管理器时需先启动 openbox 才能可靠投递点击/按键。
4. 沙箱无声卡，音频走 ALSA null device，无法实听音色；DSP 正确性以系数计算与配置/曲线表现验证，不要声称已实听。
5. **Windows 交叉编译**：`rustup target add x86_64-pc-windows-gnu` + 安装 `mingw-w64`（`gcc-mingw-w64-x86-64`）提供链接器；`gpui` 含 `gpui-pre-windows` / `gpui-fast-windows` 平台后端，可交叉编译。沙箱无法运行 `.exe`，只保证编译产出，不声称已实机运行。

## 5. 配置与兼容性

1. 新增配置字段必须使用 `#[serde(default)]`，保证旧 `config.json` 能加载，不丢失用户已有设置。
2. 配置路径：`~/.config/groove-rs/config.json`；所有改动通过 `save_config()` 持久化。
3. 任何影响播放路径的改动都要保证"实时生效"：通过共享状态（如 `EqController`）推送，而不是要求重启播放。

## 6. 回复与交付

1. 最终回复用中文，直接回答需求，汇总关键结果（改了什么文件、验证结论、压缩包路径）。
2. 视频/图片/报告等可视化结果用 `present_files` 呈现给用户。
3. 不夸大：未实现的能力（如插件动态加载、SMTC、元素级亚克力）如实标注为未实现/远期。

---

_本规则由用户于 2026-12-06 确认：后续所有需求先经助手润色确认后写入需求文档；需求过程与功能结构保持清晰对应；每次修改完成后对整个工程项目（含源码与双平台二进制）压缩打包。2026-12-06 v1.2 追加：交付需含 Windows 二进制、打包固定命名 `groove-rs.tar.gz`、打包排除参考/概念图。_
