# groove-rs 插件协议

版本：协议 v1（宿主 groove-rs ≥ 0.2.3；`metadata` / `scrobble` / `eq-preset` /
`theme` / `now-playing-info` / `badge` 能力需 ≥ 0.2.4；0.2.5 起 stdin/stdout
明确为 UTF-8、插件失败在设置页调试信息可见，字段语义不变）

插件是**进程外**的外部程序。宿主通过插件的 stdin/stdout 用 JSON 行协议调用：
每次调用启动一个独立进程，写入一行 JSON 后关闭 stdin，插件把回复写成一行
JSON 到 stdout 后退出。插件崩溃、卡死或输出垃圾都不会影响播放——宿主有
超时强杀和响应大小上限。

## 安装与发现

把插件目录放进默认插件目录（Windows：`%APPDATA%\groove-rs\plugins\`；
Linux：`~/.config/groove-rs/plugins/`），或在配置 `plugins.search_paths`
里添加搜索路径。重启后在设置页「插件」分组里启用。**插件默认禁用**，
必须手动启用，启用状态保存在配置 `plugins.enabled`。

搜索路径下的每个子目录（以及搜索路径本身）若含 `plugin.json` 即视为一个
插件。manifest 无效、id 重复的插件会被跳过，原因显示在设置页插件分组。

## plugin.json（manifest）

```json
{
  "protocol_version": 1,
  "id": "my-plugin",
  "name": "我的插件",
  "version": "1.0.0",
  "author": "作者",
  "description": "一句话说明",
  "entry": ["python3", "main.py"],
  "capabilities": ["events", "lyrics"]
}
```

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `protocol_version` | 否 | 协议版本，缺省按 1 处理（旧插件兼容）；大于宿主支持版本会被拒绝 |
| `id` | 是 | 1–64 位字母/数字/`-`/`_`/`.`，全局唯一 |
| `name` | 是 | 显示名，≤128 字符 |
| `version` | 否 | 插件自身版本，显示用 |
| `author` | 否 | 作者，显示用 |
| `description` | 否 | 说明，显示用 |
| `entry` | 是 | 入口命令**数组**（argv），1–16 个元素，不走 shell 拼接 |
| `capabilities` | 是 | 能力声明，至少一项，见下表；未知能力导致整个插件被拒绝 |

`entry[0]` 含路径分隔符或存在于插件目录时按相对插件目录解析，否则走
PATH 查找。插件进程的工作目录是插件目录，相对路径读写都以它为基准。
manifest 文件上限 64KB。

### Windows 入口注意事项

- `.bat` / `.cmd` 入口自动经 `cmd /C` 启动（Windows 不能直接 exec 批处理）。
- 入口写 `python3` 或 `python` 时，Windows 上依次尝试 `python`、`py -3`、
  `python3`，避开 Microsoft Store 的 python3 存根；示例插件不用改
  manifest 即可在 Windows 上跑（前提是装了 Python）。某个候选找不到、或
  请求类调用时退出码非零且无输出（存根特征）会尝试下一个候选；事件类
  调用不重试，避免有副作用的事件执行两次。
- 插件进程以无窗口方式启动（`CREATE_NO_WINDOW`），不会每次切歌闪黑窗口。

## 通用格式

宿主 → 插件，一行 JSON。事件通知（无回复）：

```json
{"type":"event","protocol":1,"event":"track_changed","track":{...}}
```

请求（需回复）：

```json
{"type":"request","protocol":1,"id":1,"method":"lyrics","track":{...}}
```

插件 → 宿主，一行 JSON（仅请求需要）：

```json
{"id":1,"result":{...}}
```

没有结果时回复 `{"id":1,"result":null}`，也可以直接不输出退出。
`protocol` 字段是宿主的协议版本，插件可忽略。

**编码：stdin 与 stdout 均为 UTF-8。** 宿主写入的一行 JSON 是 UTF-8，
插件回复也必须是 UTF-8（非 UTF-8 输出会被丢弃并记录失败）。宿主启动
插件时会设置环境变量 `PYTHONUTF8=1`，Python 插件在 Windows 上因此也
按 UTF-8 读写标准流，不受系统代码页（如 GBK）影响；其他语言插件请
自行按 UTF-8 解码 stdin、编码 stdout。

### track 对象

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `title` / `artist` / `album` / `album_artist` | string | 显示用元数据（缺失时为 Unknown 占位） |
| `duration_secs` | number | 时长（秒） |
| `year` | number \| null | 年份 |
| `genre` | string | 流派，可能为空 |
| `path` | string | 本地文件绝对路径 |
| `format` | string | 格式标签，如 `FLAC` |

### 超时与上限

| 项 | 值 |
| --- | --- |
| 事件通知超时 | 3 秒 |
| 请求超时 | 5 秒 |
| 响应大小上限 | 256KB（超限整条丢弃） |
| 插件数量上限 | 128 |

超时后宿主强杀插件进程（Windows 上连同其子进程树）。坏 JSON、字段
类型不对、超长文本都会被丢弃或截断，不会让宿主崩溃。多插件提供同类
结果时按发现顺序依次询问，第一个可用结果生效（`eq-preset` / `theme`
例外：全部收集）。

插件失败不再静默：启动失败、退出码非零、回复不是有效 JSON、stdout
不是 UTF-8、超时等，最近一次失败（插件 id + 原因）显示在设置页
「调试信息 → 插件最近失败」，并追加写入系统临时目录的
`groove-rs-plugin.log`。回复 `result: null` 或无输出正常退出是合法的
「无结果」，不算失败。

## 能力一览

| 能力 | 触发时机 | 宿主发送 | 插件回复 |
| --- | --- | --- | --- |
| `events` | 切歌/暂停/继续 | event: `track_changed`/`paused`/`resumed` | 无 |
| `lyrics` | 歌曲无本地歌词时 | request `lyrics` | `{"lyrics":"..."}` |
| `metadata` | 元数据不全时 | request `metadata` | 见下 |
| `scrobble` | 听满阈值时 | event: `scrobble` | 无 |
| `eq-preset` | 启动/启用插件时 | request `eq_presets` | `{"presets":[...]}` |
| `theme` | 启动/启用插件时 | request `themes` | `{"themes":[...]}` |
| `now-playing-info` | 切歌时 | request `now_playing_info` | `{"text":"...","tags":[...]}` |
| `badge` | 启动/切歌时 | request `badge` | `{"text":"..."}` |

### events

切歌、暂停、继续时后台通知，不等回复。`event` 取值
`track_changed` / `paused` / `resumed`，带 `track`。

### lyrics

歌曲没有内嵌歌词和同名 `.lrc` 时询问。回复 `result.lyrics` 为 LRC
时间轴文本或纯文本。生效后歌词来源在调试信息中标注「插件 <id>」。

### metadata

当前歌曲艺术家/专辑/年份/流派有缺失时询问。回复字段均可选：

```json
{"id":1,"result":{"title":"...","artist":"...","album":"...","year":2020,"genre":"Rock"}}
```

宿主**只填空字段**，不覆盖文件标签；结果只用于显示，**不写回文件**。
文本字段 ≤512 字符，`year` 须在 1900–2100。补全后调试信息「元数据
来源」标注「插件 <id>（补全）」。

### scrobble

一首歌播放达到阈值时通知一次：真实收听满时长的 50% 或 4 分钟（取先
到者），时长 ≤30 秒的歌不触发。按实际播放状态累计的秒数判定，拖动
进度条跳过的部分不算收听。事件带 `track` 和 `played_secs`（真实
收听秒数）。
适合做播放统计、上报 Last.fm 类服务（网络请求由插件自己发）。

### eq-preset

宿主启动和启用插件时询问，回复预设列表（每插件最多 32 个）：

```json
{"id":1,"result":{"presets":[{"name":"人声靠前","bands":[-2,0,4,3,1],"preamp":-2}]}}
```

`bands` 恰好 5 个数，对应 60/230/910/3600/14000 Hz，单位 dB，宿主
钳制到 ±12；`preamp` 可选，同样钳制。预设出现在设置页「均衡器 →
插件预设」，点击真正应用到音频链路。

### theme

宿主启动和启用插件时询问，回复主题列表（每插件最多 16 个）：

```json
{"id":1,"result":{"themes":[{"name":"落日橙","dark":true,
  "colors":{"accent":"#ff7a1a","accent_hover":"#ff9440","bg":"#17110d",
            "surface":"#2a2019","text":"#f7ede4","text_secondary":"#b8a696"}}]}}
```

颜色必须是 `#RRGGBB` 十六进制，非法色值丢弃该颜色；六个颜色字段均
可选，缺失的回退内置配色；一个可用颜色都没有的主题整条丢弃。`dark`
可选，声明主题是深色还是浅色。主题出现在设置页「外观 → 插件主题」，
点击真正应用；点内置强调色即恢复内置主题。选中的插件主题会持久化，
下次启动自动恢复（插件仍启用时）。

### now-playing-info

切歌时询问，回复附加文本和标签，显示在正在播放页艺术家下方（次级
位置，不破坏主布局），可在设置页「正在播放 → 插件附加信息」开关：

```json
{"id":1,"result":{"text":"一段附加说明","tags":["标签1","标签2"]}}
```

`text` 截断到 200 字符，`tags` 最多 6 个、每个截断到 24 字符。
两者都空视为无结果。

### badge

启动和切歌时询问，回复短文本显示在底部播放栏标题旁的徽标里：

```json
{"id":1,"result":{"text":"UI演示"}}
```

`text` 截断到 24 字符（播放栏显示时再截断到约 12 字符，避免顶掉
艺术家名）。多个 badge 插件取第一个可用结果；禁用提供当前徽标的
插件会立即清除徽标，切歌后无徽标结果也会清除上一首的徽标。

## 安全边界

- 插件是本地程序，**启用即授予其以你的身份运行的权限，没有沙箱**。
  只启用可信来源的插件。插件能读 `track.path` 指向的音乐文件，也能
  自己联网（scrobble 上报等），宿主不拦截。
- 宿主侧限制：默认禁用、manifest ≤64KB、响应 ≤256KB、调用超时强杀、
  入口命令 argv 数组不经 shell、颜色/文本/数值全部校验钳制。
- 插件输出只被当作数据解析，永远不会被当作命令执行。

## 完整示例

最小插件（事件记录 + 徽标），目录结构：

```
my-plugin/
  plugin.json
  main.py
```

`plugin.json`：

```json
{
  "protocol_version": 1,
  "id": "my-plugin",
  "name": "我的插件",
  "version": "1.0.0",
  "entry": ["python3", "main.py"],
  "capabilities": ["events", "badge"]
}
```

`main.py`：

```python
#!/usr/bin/env python3
import json, sys

msg = json.loads(sys.stdin.readline())
if msg.get("type") == "event":
    track = msg.get("track") or {}
    with open("play.log", "a", encoding="utf-8") as f:
        f.write(f"{msg.get('event')}: {track.get('artist','')} - {track.get('title','')}\n")
elif msg.get("method") == "badge":
    print(json.dumps({"id": 1, "result": {"text": "我的徽标"}}, ensure_ascii=False))
```

仓库 `examples/plugins/` 下有三个可直接试的示例：`now-playing-log`
（events）、`lyrics-demo`（lyrics）、`ui-demo`（theme / eq-preset /
now-playing-info / badge / metadata / scrobble）。把示例目录拷进插件
目录、设置页启用即可。
