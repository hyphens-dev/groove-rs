# Groove RS

一个用 **GPUI Kit** 复刻 Windows 10 Groove 音乐界面的、可实际播放本地音乐的桌面播放器。

这是可行性评估的落地产物：不是静态原型，而是能扫描音乐库、读取 ID3/FLAC 元数据、提取专辑封面、播放/暂停/切歌/拖动进度/调节音量、搜索、折叠侧栏、进入"正在播放"全屏页的完整应用。

## 界面预览

> 截图由 CI 在 Windows 上自动生成（`groove-rs.exe --screenshots screenshots`，内置演示曲库），界面改动后随构建更新。

| 主视图 | 正在播放 |
| --- | --- |
| ![主视图](screenshots/main.png) | ![正在播放](screenshots/now-playing.png) |

| 歌词 | 专辑详情 |
| --- | --- |
| ![歌词](screenshots/lyrics.png) | ![专辑详情](screenshots/album.png) |

| 播放队列 | 均衡器 |
| --- | --- |
| ![播放队列](screenshots/queue.png) | ![均衡器](screenshots/equalizer.png) |

| 设置 | 迷你播放器 |
| --- | --- |
| ![设置](screenshots/settings.png) | ![迷你播放器](screenshots/mini.png) |

## 运行

```bash
cd groove-rs
cargo run --release -- /path/to/your/music
```

或直接运行已编译好的二进制：

```bash
./target/release/groove-rs /path/to/your/music
```

## 跨平台构建（含 Windows）

项目可交叉编译出 Windows 可执行文件（`x86_64-pc-windows-gnu`）：

```bash
# 一次性准备（Linux 宿主机）
rustup target add x86_64-pc-windows-gnu --toolchain nightly
sudo apt-get install -y gcc-mingw-w64-x86-64

# 构建
cargo build --release --target x86_64-pc-windows-gnu
# 产物：target/x86_64-pc-windows-gnu/release/groove-rs.exe
```

> Windows 版通过 vendor 补丁 `vendor/gpui-pre-windows` 将 HLSL 着色器**内嵌进二进制并在运行时编译**，因此无需 Windows 专有的 `fxc` 预编译步骤，产物自包含。`groove-rs.exe` **只依赖 Windows 10 自带的系统 DLL**（`kernel32` / `user32` / `d3d11` / `d3dcompiler_47` / `dwrite` / `dwmapi` 等），不需要额外安装任何运行库——用 `objdump -p groove-rs.exe | grep "DLL Name"` 可自行核对。
>
> 早期构建产物曾意外链接到 `icuuc.dll`（非 Windows 系统组件），导致双击后**加载期即退出、无任何提示**的"闪退"；该依赖已被移除。

### Windows 上运行

1. 把 `groove-rs.exe` 放到任意目录（**不要**只放在压缩包里直接双击）。
2. 双击运行；或把音乐文件夹拖到 exe 上；或在命令行里传目录，便于看到报错：
   ```bat
   groove-rs.exe "D:\Music"
   ```
3. 若仍然闪退，日志会写在 `%TEMP%\groove-rs-startup.log` 和 `%TEMP%\groove-rs-crash.log`，启动阶段与崩溃位置都在里面，直接把这个文件发回来即可定位。

也可以把自己的音乐目录传进去：

```bash
cargo run --release -- /path/to/your/music
```

不传参数时扫描上次记住的音乐文件夹，其次 `~/Music`（Windows 为 `%USERPROFILE%\Music`）。

> 构建需要 nightly 工具链与 `RUSTC_BOOTSTRAP=1`（本项目已通过 `rust-toolchain.toml` 和 `.cargo/config.toml` 固定）。原因是上游 `gpui-pre` 0.3.15 快照使用了尚未稳定的标准库 API；此外项目内置了两份 vendor 补丁：`gpui-pre-macros`（替换 `trim_prefix`）与 `gpui-pre-windows`（内嵌 HLSL 着色器、运行时编译，使 Windows 二进制可在 Linux 交叉编译且自包含）。

## v0.2.9 新增能力

- **自定义播放列表**：「播放列表」页不再占位——可新建/重命名/删除任意多个列表，左侧选列表、右侧虚拟化曲目表，支持可搜索的歌曲选择器、歌曲表行尾 `+` 一键加入、从列表移除并直接播放。列表按**文件路径**存储并随配置持久化，重新扫描或更换音乐目录后仍有效。
- **增量扫描索引缓存**：扫描结果（含标签、内嵌/`.lrc` 歌词与封面路径）写入 `~/.config/groove-rs/index-cache.json`（Windows 为 `%APPDATA%\groove-rs\index-cache.json`）；文件 `size + mtime`、同名 `.lrc` 指纹与缓存封面均有效时直接复用，仅重解析变更文件，并清理已删除条目。启动日志记录 `index hits/misses`。
- **专辑网格虚拟化**：专辑墙按可见行渲染（`uniform_list`），列数与行高随窗口宽度和封面尺寸动态计算，大曲库滚动不再全量布局。
- **Linux MPRIS2 媒体键**：通过 zbus 注册 `org.mpris.MediaPlayer2.groove-rs`，支持桌面媒体键/浮窗的播放、暂停、播放/暂停、上一首、下一首、停止，并实时推送 `PlaybackStatus`、`xesam:title/artist/album`、`mpris:trackid` 与 `mpris:artUrl`；Windows 仍使用 SMTC。

## 已实现的功能

| 功能 | 说明 |
| --- | --- |
| Groove 风格 UI | 自绘标题栏、半透明面板；**Mode 三态**（浅色/深色/跟随系统）与 5 套强调色（Groove 蓝/靛紫/青碧/珊瑚红/琥珀金） |
| 左侧导航栏 | 首页 / 我的音乐 / 电台 / 浏览 / 播放列表 / 设置，**每个导航项可单独显示/隐藏**，宽度可调（窄/标准/宽），可折叠为图标模式，亚克力渐变与底部用户区可开关 |
| 封面墙 | 自动从音频标签提取封面；没有封面时按专辑名生成渐变封面；封面尺寸可调（小/标准/大），横幅/网格可独立开关 |
| 专辑详情页 | 点击专辑进入：取色自封面渐变头部（大封面 + 专辑名 + 歌手 + 年份 + 播放/随机/返回），多列曲目表（#/标题/专辑/年份/时长，列可自定义） |
| 歌曲列表 | 标题、歌手、专辑、时长，当前播放高亮；专辑列/年份列/封面列可独立开关，行高可调 |
| 搜索 | 顶部搜索框实时过滤歌曲与专辑 |
| 播放控制 | 播放/暂停、上一首/下一首、随机、循环（关/列表/单曲），按钮尺寸可调（小/标准/大），随机与循环按钮高亮显示当前状态 |
| 进度与音量 | 可拖动 Slider，进度由 rodio 实际播放位置驱动 |
| 正在播放页 | 模糊封面背景；**两种布局**：经典居中 / 封面在左 + 歌词在右；控件只显示一套（不再与底部播放条重复） |
| 同步歌词 | 优先读内嵌歌词标签（USLT/LYRICS/©lyr，同步或纯文本），其次同名 `.lrc`（多时间戳、`[offset:]` 偏移、GBK 编码），按播放进度高亮并自动滚动到当前行；无歌词时生成演示时间轴 |
| 播放队列 | 底部队列按钮打开右侧抽屉，显示全部曲目、当前高亮、点击跳转 |
| 自定义播放列表 | 左侧多选列表管理与右侧曲目表，支持新建/重命名/删除、搜索加歌、`+` 快捷加入、移除与整表播放；按文件路径持久化，重扫不丢 |
| 增量扫描缓存 | 音频大小/修改时间与 `.lrc`、封面指纹命中时直接复用旧索引，二次启动扫描显著加快 |
| 迷你播放器 | 一键将窗口收起为概念图风格小窗，封面取色的半透明亚克力背景 + 循环/上一首/大圆播放/下一首/随机五键。**概念图四种样式**：① 封面卡片（420×148，左上封面+曲名左对齐）、② 极简居中（420×148，无封面+曲名居中）、③ 方形封面（340×500，大封面在上、进度条压底、曲名与控件在下）、④ 悬浮控件（340×340，模糊封面铺满、控件悬浮中部、白色圆环播放键）。小窗内点右上样式图标或按 `Ctrl+Shift+M` 循环切换，设置页也可直接选；点最右还原按钮恢复全窗 |
| 快捷键 | `Space` 播放/暂停、`←/→` 切歌、`Esc` 进入/退出正在播放页、`Ctrl+Q` 播放队列、`Ctrl+M` 迷你播放器、`Ctrl+Shift+M` 切换小窗样式、`Ctrl+L` 切换正在播放布局、`Ctrl+E` 均衡器面板 |
| 本地音乐库 | 支持 mp3 / flac / wav / ogg / m4a（含 ALAC）/ aac / aiff，递归扫描（后台扫描不卡界面；opus 无可用解码器，不再扫入） |
| 均衡器 | **真实 DSP**（RBJ 双二阶滤波器链，作用于实际音频）+ 5 段图示均衡器；播放中实时生效；11 种预设（Flat/Rock/Pop/Jazz/Classical/Bass Boost/Treble Boost/Vocal/Electronic/Acoustic/Loudness）；前置放大；实时频率响应曲线；面板可用播放栏按钮或 `Ctrl+E` 打开（原版 Groove 功能增强版） |
| **配置持久化** | 所有设置自动保存到 `~/.config/groove-rs/config.json`（Windows 为 `%APPDATA%\groove-rs\config.json`），原子写入，旧配置缺字段逐项回退、数值钳制、损坏文件备份为 `.bak`；设置页显示配置文件路径 |
| 记住播放状态 | 音量、随机、循环、上次歌曲与进度、音乐文件夹重启恢复（暂停状态，点播放从原进度续播） |
| 音质标签 | 列表与播放栏显示 Hi-Res / FLAC 小标签（可关），采样率/位深/码率/声道读自文件属性 |
| 调试信息 | 设置页「调试信息」分组：版本、音乐库规模、音频引擎、队列、当前歌曲格式/歌词来源/路径、配置与日志路径 |
| 重新扫描 | 设置页「播放」分组可不重启重新扫描音乐文件夹；空库时有引导页 |

## 自定义能力

播放器的每个主要功能与布局都暴露为可编辑设置，改动即时生效并自动写入 JSON 配置：

| 类别 | 可自定义项 |
| --- | --- |
| 外观 | Mode 三态、5 套强调色、侧栏亚克力渐变、侧栏用户区、侧栏宽度 |
| 导航 | 首页/我的音乐/电台/浏览/播放列表 各自的显示开关 |
| 音乐库 | 顶部横幅、专辑网格、歌曲列表、封面取色头部、列表列（专辑/年份/封面）、专辑封面尺寸 |
| 正在播放 | 布局（经典/歌词）、模糊封面背景、歌词显示、侧栏展开态 |
| 播放控件 | 按钮尺寸、迷你播放器开关、4 种小窗样式 |
| 均衡器 | 启用开关、预设、前置放大、5 段增益、实时频率响应曲线（面板内调节） |

配置文件示例（`~/.config/groove-rs/config.json`）：

```json
{
  "mode": "Dark",
  "accent_index": 0,
  "control_scale": 1.0,
  "sidebar": { "width_expanded": 226, "collapsed": false, "acrylic": true,
               "show_home": true, "show_radio": true, "show_settings": true, "...": "..." },
  "now_playing": { "layout": "centered", "show_blurred_backdrop": true, "show_lyrics": true },
  "library": { "show_hero": true, "show_album_grid": true, "show_song_list": true },
  "equalizer": { "enabled": false, "preset": "Flat", "bands": [0,0,0,0,0], "preamp": 0 },
  "plugins": { "enabled": [], "search_paths": [] }
}
```

也可以直接编辑该文件做精细调整（例如把 `width_expanded` 设成任意像素值），重启应用即可加载。

## 插件系统

进程外插件：插件是外部程序，宿主通过 stdin/stdout 的 JSON 行协议调用，每次调用独立进程、带超时，插件崩溃或卡死不影响播放。插件**默认禁用**，在设置页「插件」里手动启用后才运行。

已接通八类能力：`events` 播放事件、`lyrics` 歌词提供、`metadata` 元数据补全（只填空字段、不写文件）、`scrobble` 播放统计、`eq-preset` EQ 预设、`theme` 主题、`now-playing-info` 正在播放附加信息、`badge` 播放栏徽标。

安装：把插件目录放进默认插件目录（Windows：`%APPDATA%\groove-rs\plugins\`；Linux：`~/.config/groove-rs/plugins/`），重启后在设置页启用。示例在 `examples/plugins/`（now-playing-log、lyrics-demo、ui-demo）。

完整协议（manifest 字段、每类能力的请求/响应、超时与安全边界、Windows 入口注意事项）见 [PLUGIN_PROTOCOL.md](PLUGIN_PROTOCOL.md)。

## 架构

```
src/
├── main.rs       # 应用入口、窗口、UI 状态与视图（含均衡器面板）
├── library.rs    # 音乐库扫描、元数据解析、封面提取与生成
├── audio.rs      # rodio 播放引擎封装（接入 EQ 源）
├── eq.rs         # 5 段均衡器 DSP：双二阶滤波器、实时参数、频率响应
├── model.rs      # Track / Album / 导航与播放模式模型
├── theme.rs      # Groove 配色 token
├── config.rs     # 持久化配置（serde JSON）+ 所有自定义项
└── plugin.rs     # 进程外插件宿主：发现/manifest/JSON 行协议/超时隔离
```

需求与源码的对应关系见 [`需求文档.md`](需求文档.md)；协作流程与打包规则见 [`agents.md`](agents.md)。

UI 完全基于 `gpui-kit` 的门面 crate，没有直接依赖 `gpui` 或 `gpui-component`。音频层独立，UI 只持有播放状态。配置层与视图解耦，视图只读取 `Config` 中的开关。

## 与 Groove 的差异

- **亚克力材质**：GPUI 没有元素级 `backdrop-filter`。本项目使用窗口级 Mica + 半透明面板 + 预模糊封面作背景来逼近，观感接近但不是像素级一致。
- **在线服务**：Groove 的电台、Browse、账号体系不在本地复刻范围内；这些导航项保留为界面占位。
- **歌词**：内嵌标签优先，其次同名 `.lrc`；都没有时用演示时间轴占位，不是真实歌词。设置页调试信息会标明歌词来源。
- **系统媒体键**：Windows 接 SystemMediaTransportControls（v0.2.6），Linux 接 MPRIS2（v0.2.9）；键盘媒体键与系统媒体浮窗可播放/暂停/切歌/停止，并显示标题/歌手/专辑/封面。Linux 需要可用的 D-Bus 会话总线，初始化失败时不影响应用内快捷键。
- **大曲库列表**：歌曲表、播放队列、专辑详情曲目与专辑网格均已虚拟化，只渲染可见行/可见行块，万首曲库滚动与播放刷新不卡。

这些差异对应可行性评估报告中的"难点"部分。

## 演示音乐

演示音乐不在源码包内；传任意音乐目录即可评估。
