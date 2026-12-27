# Aurora Music

[![Release](https://img.shields.io/github/v/release/wunian-dev/aurora-music?style=flat-square&color=7c6bd9)](https://github.com/wunian-dev/aurora-music/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/wunian-dev/aurora-music/total?style=flat-square&color=7c6bd9)](https://github.com/wunian-dev/aurora-music/releases)
[![License](https://img.shields.io/github/license/wunian-dev/aurora-music?style=flat-square&color=7c6bd9)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%20%2F%2011-7c6bd9?style=flat-square)](#下载)


<p align="center"><img src=".github/splash.png" alt="Aurora Music" /></p>

本地音乐播放器。**Tauri 2 + React/TS + Rust 后端**，替代原 PySide6 版本。

- 壳：Tauri 2（Rust 内核 + 系统 WebView2，非 Electron）
- 前端：React 18 + TypeScript + Vite + Tailwind + 自建 shadcn 风格组件 + Framer Motion
- 后端：Rust `#[tauri::command]`，负责文件读写、音频头解析、歌词解析、目录扫描、设置持久化、网络导入、系统调用
- 播放：**Rust 端 PCM 解码 → ring buffer → WASAPI 输出**（共享 / 独占两种），EQ、动态链、FFT 全在 Rust 里跑，前端只负责把频谱画出来
- 视觉：玻璃拟态工作台 —— 9 套主题（梦幻紫 / 雾蓝 / 翡翠绿 / 黑白灰 / 烈焰红 / 暖纸 / 深海蓝 / 尊贵金 / **暗黑**），外观页 3×3 选择
- 扩展：自定义音源脚本（兼容洛雪 `lx` 协议，本地 / 在线导入）、在线收听（边下边播 + 本地缓存）、网络下载（网易云 / 酷狗 / QQ音乐 / 酷我 / 咪咕）、听歌成就、曲库体检、软件内更新下载

## 技术特性

### 输出：能真的做到比特完美

- **WASAPI 独占**——绕开 Windows 系统混音器，样本直送设备。共享模式必然过一
  次重采样与混音，独占是唯一能听到原始位的路径。
- **格式回退链** `F32 → S24_3LE → S24_4LE → S16`。大量消费级声卡（Realtek ALC、
  多数 USB 小尾巴）在独占模式下直接拒绝 `IEEE_FLOAT`，只收 PCM；没有这条链，
  用户打开独占也永远到不了比特完美。
- **采样率策略**——默认恒定 48 kHz，切歌零重建、不断音；需要逐轨精确时打开
  「跟随歌曲采样率」，44.1 kHz 的曲子以 44.1 kHz 直出（代价是每首重开设备，
  静音 0.3–0.5 秒）。
- **位深转换抖动**——降到 16 位时用 TPDF 抖动，不是直接截断；
  `to_i16 / to_i24 / to_i32` 全部按 2ⁿ 位级精确缩放。

![音频输出设置](docs/screenshots/output.jpg)

> 设置 → 音频输出。独占生效时卡片直接标出「比特完美 · 独占 · 无重采样 · S24_4LE」
> 与当前采样率；下面四项条件逐条打勾，不满足就明说哪一条没满足。

### 处理：六段动态链，顺序不可调

次声滤除 → 动态低频 → 谐波激励 → 压缩 → 立体声加宽 → 混响。

这个顺序是设计约束，不是随手排的：次声必须最先（否则低频提升会把 20 Hz 以下
放大到过载），压缩与加宽必须在混响之前（否则混响尾会被压出呼吸感）。

另有 **6 段参数 EQ**（60 / 150 / 400 / 1k / 2.4k / 15k Hz，Q = 0.707），带
**级联峰值预衰减**——算的是六段叠加后的真实峰值，而不是简单给每条减 3 dB。

### 界面

- **48 段实时频谱**：真实 PCM 做 FFT，峰值保持 + 电平跟随 + 软拐点
- **逐字歌词扫色**：按字定时推进，长音有单独的字形隆起动画（阈值可调）；无时间轴的纯文本歌词自动降级为静态展示
- **桌面歌词**：独立透明置顶窗口，不占主窗口版面
- **任务栏迷你歌词条**：贴任务栏显示封面、歌名与当前歌词；托盘图标变多时自动左移避让；左侧竖线可拖动到屏幕任意位置（拖回任务栏即吸附），位置不持久化；设置 → 歌词页开关
- **9 套主题**：浅色 8 套 + **暗黑主题**（深灰黑画布 / 深色玻璃 / 冷紫强调，整套令牌覆盖，不改布局）；外观页 3×3 网格切换
- **列表正序 / 倒序**：表头首列一键切换，独立持久化（`listDesc`）；倒序时序号仍对标正序，拖动排序与正序完全一致；上一首/下一首、任务栏迷你条均跟随列表方向
- **睡眠定时**：固定档位（15/30/45/60/90 分钟）+ 自定义分钟数 + 播完当前歌曲暂停；倒计时显示，可随时取消
- **歌曲信息编辑**：右键菜单「编辑歌曲信息…」/ 体检「手动补全」——逐首编辑歌名、歌手、专辑、封面（本地选图 + 裁切器，输出 512×512）、歌词文件；只回写你改动过的字段，同时写回音频内嵌标签
- **播放记忆**：记住上次播的歌曲与进度，下次启动自动续播
- **最小化到托盘**：默认关闭窗口即最小化到托盘，可设置改为直接退出
- **契约机器守护**：`scripts/check-contract.mjs` 在每次 build 前比对 Rust 命令
  签名与前端 `invoke` 参数，对不上直接中止打包

### 网络下载与在线收听

- **多平台搜索 / 下载**：网易云、酷狗、QQ音乐、酷我、咪咕（聚合搜索，按音质降级链取链，自动回写标签与内嵌封面）
- **在线收听**：搜索结果每行「在线收听」——先预检真能播（320k 优先，Range 拉前 64KB 校验音频魔数）才加入歌曲列表；边缓存到本地边播放，缓存可离线复用（上限 1GB，LRU 自动淘汰，关于页可查看 / 清理）；自动内嵌封面与歌词；列表 / 播放页 / 体检带「在线」标识；同一首歌已下载本地版时直接播放本地版，下载完成后自动替换在线版
- **自定义音源脚本**：兼容洛雪 `lx` 协议（`lx.request` / `lx.utils` / `inited` / `request` / `updateAlert`），本地导入或在线导入，隔离沙箱运行；启用后可作为取链 / 歌词 / 封面的来源，脚本失败自动回落内置源并显示原因
- **音源脚本失败免责**：自定义音源失败时提示第三方脚本原因，与内置音源无关

### 曲库体检与听歌成就

- **曲库体检**：7 个维度（缺失文件 / 重复曲目 / 标签残缺 / 低码率·假无损 / 无歌词 / 无封面 / 命名不规范），只读扫描；支持一键补全、手动补全、批量改名、重下高音质、导出 CSV；在线歌曲同样参与体检（命名维度自动跳过）
  - **无歌词 / 无封面拆分**：可分别独立处理
  - **一键补全**：歌词/封面/标签，按维度自动带对应项
  - **手动补全**：逐首手动编辑歌曲信息（歌名/歌手/专辑/封面/歌词）
  - **重下高音质**：低码率歌按下载设置音质重新下载，完成后旧低码率文件自动移入回收站
  - **命名不规范**：提示直接给出规范建议（「歌手 - 歌名」格式、去掉括号/下划线/网址）；批量改名同时写回文件标签
- **听歌成就**：段位 / 隐藏成就 / 奖杯动画 / 侧栏红点，统计听歌时长、天连续、不同歌曲数、深夜听歌等；在线歌曲与本地歌曲一并计入
- **听歌统计**：概览四卡（累计时长/不同歌曲/累计播放/今日已听）+ 最近 14 天柱状图 + 最常听歌曲/歌手 + 一周分布

### 软件内更新

- 启动后台检查新版本（只提示不自动安装）：标题栏「新版本」徽标 + 弹窗展示更新说明
- 支持**软件内直接下载**安装包（GitHub 直链，失败自动切换国内镜像；SHA-256 校验与大小/PE 头校验；带进度条；关闭弹窗不中断，完成后标题栏亮红点）
- 下载完成后可「立即安装」启动安装向导（等价双击安装包，非静默安装），或「打开所在文件夹」定位到安装包

### 数据安全

音乐库与设置用「临时文件 + 原子 rename」落盘，写一半断电也不会留下半个 JSON；
首次启动自动接管旧版 `%APPDATA%\PersonalMusicPlayer` 的歌单。

## 界面

| 主界面 | 桌面歌词 |
|---|---|
| ![主界面](docs/screenshots/main.jpg) | ![桌面歌词](docs/screenshots/lyrics.jpg) |

| 音效链与 EQ | 启动页 |
|---|---|
| ![音效](docs/screenshots/eq.jpg) | ![启动页](docs/screenshots/welcome.jpg) |

| 暗黑主题主界面 | 外观页（9 主题 3×3） |
|---|---|
| ![暗黑主题](docs/screenshots/dark.jpg) | ![外观主题](docs/screenshots/themes.jpg) |

| 搜索与在线收听 | 自定义音源脚本 |
|---|---|
| ![搜索](docs/screenshots/search.jpg) | ![音源脚本](docs/screenshots/sources.jpg) |

| 曲库体检 | 听歌成就 |
|---|---|
| ![曲库体检](docs/screenshots/health.jpg) | ![听歌成就](docs/screenshots/achievements.jpg) |

## 下载

不想装 Rust / Node 环境的话，直接取现成安装包：

| 版本 | 大小 | 下载 |
|---|---|---|
| **安装版** | 4.2 MB | [Aurora-Music-2.6.5-Setup.exe](https://github.com/wunian-dev/aurora-music/releases/latest/download/Aurora-Music-2.6.5-Setup.exe) |
| **便携版** | 10.8 MB | [Aurora-Music-2.6.5-Portable.exe](https://github.com/wunian-dev/aurora-music/releases/latest/download/Aurora-Music-2.6.5-Portable.exe) |

- 安装版：装进系统，带开始菜单与卸载项
- 便携版：免安装，解压即用，不写注册表

全部版本见 [Releases](https://github.com/wunian-dev/aurora-music/releases)。

## 目录

```
src/                    前端
  lib/native.ts         Rust 引擎封装：位置 / 频谱 / 独占状态事件、抖动熔断
  lib/api.ts            Rust 命令的类型化封装
  lib/karaoke.ts        逐字扫色与长音判定
  lib/audio.ts          Web Audio 引擎（浏览器预览模式用，桌面版走 Rust 引擎）
  store/                zustand：库、播放器、设置、提示
  components/           界面（NowPlaying / Lyrics / Queue / Visualizer / 下载搜索 / 音源脚本 / 体检 / 成就 / 更新提示…）
  LyricsWindow.tsx      桌面歌词（独立窗口，透明置顶）
src-tauri/src/
  audio/                解码 → ring → 输出；EQ / 动态链 / 频谱 / WASAPI 独占
  native_playback.rs    Rust 播放引擎：装载、起播、seek、排空、位置现算
  state.rs              Song/Playlist/OnlineMeta 模型 + 原子落盘 + 旧版数据迁移
  online.rs             在线收听：预检 / 缓存 / 封面内嵌 / 歌词落盘 / 1GB LRU / 去重
  library_health.rs     曲库体检（6 维度）
  sources/              自定义音源脚本（洛雪 lx 协议桥 / 沙箱运行时 / 校验 / 更新提示）
  audio_meta.rs         MP3/FLAC/WAV/OGG/MP4 时长解析（读文件头，零依赖）
  lrc.rs                LRC / SRT 解析（UTF-8 / GBK 自动识别，支持 offset）
  media.rs              media:// 协议：Range 分段 + CORS
  download/             网络导入：平台 adapter + 任务队列 + 标签回写 + 版本检查
  commands.rs           全部命令 + 后台线程调度
  shutdown.rs           退出流程（门闩 + 有界清理）
```

## 开发

双击根目录的批处理（推荐，会自动补齐 Cargo 路径）：

- `启动开发版.bat` —— 开发模式，前端热更新、Rust 改动自动重编译
- `一键打包发布版.bat` —— 出 `release\Aurora Music.exe`

命令行等价：

```bash
npm install
npm run tauri:dev        # 开发（热更新）
npm run tauri:build      # 产出安装包 target/release/bundle/nsis/
```

浏览器里看界面（无需 Tauri 运行时，数据为内存替身）：

```bash
npm run preview:build && npm run preview:serve   # http://localhost:4180/preview.html
```

## 快捷键

| 键 | 作用 |
|---|---|
| 空格 | 播放 / 暂停 |
| Ctrl + ←/→ | 上一首 / 下一首 |
| Ctrl + ↑/↓ | 音量 ±5 |
| Ctrl + O | 导入音频文件 |
| Ctrl + Shift + O | 导入文件夹 |
| Ctrl + L | 开关桌面歌词 |
| Ctrl + K | 聚焦搜索 |

## 数据位置

`%APPDATA%\com.fiveyears.auroramusic\`

- `library.json` 音乐库与歌单（临时文件 + 原子 rename 写入）
- `settings.json` 音量 / 播放模式 / 音效 / 主题 / 歌词样式
- `cache/songs`、`cache/lyrics` 网络导入缓存
- `stream/` 在线收听缓存（音频 + 同名 `.lrc` 歌词，上限 1GB，LRU 自动淘汰）
- `updates/` 软件内更新下载的安装包

首次启动会自动接管旧版 `%APPDATA%\PersonalMusicPlayer\music_data.json` 的歌单。


## 常见问题（FAQ）

**Q：怎样才能实现比特完美输出？**

A：开启 WASAPI 独占模式，并让声卡接受对应的 PCM 格式。设置 → 音频输出会逐条显示「比特完美 · 独占 · 无重采样」等条件是否满足。

**Q：在线收听与下载的音源来自哪里？**

A：内置聚合搜索网易云、酷狗、QQ 音乐、酷我、咪咕，并支持导入兼容洛雪 lx 协议的自定义音源脚本；脚本失败会显示第三方原因并自动回退内置源。

**Q：在线缓存会占用多少磁盘？**

A：缓存上限 1 GB，按 LRU 自动淘汰；可在「关于」页查看占用或一键清理。

**Q：关闭窗口后音乐还会继续播放吗？**

A：默认关窗最小化到系统托盘、播放不中断；可在设置中改为直接退出。

**Q：支持哪些音效与显示特性？**

A：六段动态链（次声滤除 → 动态低频 → 谐波激励 → 压缩 → 立体声加宽 → 混响）、6 段参数 EQ、48 段实时频谱、逐字歌词扫色与桌面歌词。

## 路线图

- 更多音频输出策略与音效预设
- 曲库体检维度与批量处理能力增强
- 听歌统计与成就体系扩展
- 软件内更新与缓存管理体验优化

## 许可证

[GPL-3.0](LICENSE)。可自由使用、修改、分发；基于本项目的衍生作品必须以同样的
GPL-3.0 协议开源。
