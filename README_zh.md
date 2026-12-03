<div align="center">
  <img src="assets/zephbar.svg" width="112" height="112" alt="ZephBar 图标" />
  <h1>ZephBar（闪念）</h1>
  <p><strong>极致轻量、零延迟、纯 Windows 原生液态玻璃 / 灵动岛质感效率启动器。</strong></p>

  <p>
    <a href="https://github.com/lijianqiao/ZephBar/releases"><img src="https://img.shields.io/github/v/release/lijianqiao/ZephBar?style=flat-square&color=1A6CF5" alt="最新版本" /></a>
    <img src="https://img.shields.io/badge/平台-Windows%2010%20%2F%2011%20x64-0EA5E9?style=flat-square" alt="支持平台" />
    <img src="https://img.shields.io/badge/技术栈-Rust%20%2B%20Win32%20%2F%20Direct2D-1D4ED8?style=flat-square" alt="Rust 纯原生" />
    <img src="https://img.shields.io/badge/体积-~2.0%20MB-18B86C?style=flat-square" alt="产物体积" />
    <a href="./LICENSE"><img src="https://img.shields.io/badge/协议-MIT-64748B?style=flat-square" alt="MIT 开源协议" /></a>
  </p>

  <p>
    <a href="./README.md">English</a> · <strong>简体中文</strong>
  </p>
</div>

---

## 项目简介

**ZephBar（闪念）** 取自 *Zephyr*（微风）与 *Bar*（悬浮指令条），完全基于 **Rust + `windows-rs`** 直调 Windows 原生图形与系统接口（Win32、DirectComposition、Direct2D、DirectWrite、IMM32、WIC、WinHTTP）构建，**彻底摒弃 Electron、WebView2 与重型跨平台运行时**。

在任意工作或娱乐界面下按下 `Alt + Space`，即可从鼠标所在屏幕顶部居中弹性展开浅白液态玻璃灵动岛，瞬间完成应用启动、百万级全盘文件秒搜、数学与汇率换算、离线/在线翻译、剪贴板历史回溯、无黑框脚本执行与闪念速记。

### 性能指标与实测表现

| 指标 | 红线 / 实测表现 |
| :--- | :--- |
| **Release 单文件体积（`ZephBar.exe`）** | **约 2.0 MB**（单可执行文件，零外部运行时） |
| **后台静默内存（专用工作集）** | **≤ 12 MB** |
| **后台静默 CPU 占用** | **0.0%**（隐藏时销毁动画定时器，100% 阻塞于 `GetMessageW`） |
| **热呼出首帧延迟** | **≤ 16 ms**（单帧 60Hz 瞬出，支持多屏 Per-Monitor DPI V2） |
| **约 300 万节点本地 `.zidx` 全盘检索** | **10–12 ms**（`memchr` SIMD + 4 核分块并发 + 只读 `mmap`） |

---

## 核心特性

- **纯原生 iOS 液态玻璃与灵动岛体验**
  - **Windows 11（22000+）**：`HostBackdropBrush` + 自定义 Direct2D 高斯模糊 + 1px 玻璃高光描边 + 60/120Hz 阻尼弹簧形变。
  - **Windows 10（1903+）**：自动优雅降级为高通透浅白磨砂圆角，保持清晰文字与丝滑动效。
  - **原生 IMM32 中文输入法支持**：微软拼音、搜狗、微信输入法、小狼毫候选框精准跟随光标。
  - **跨进程鼠标穿透微胶囊提示**：状态反馈不抢焦点、不挡操作，1.5 秒自动弹性收起。
- **三层自动择优全盘文件秒搜**
  1. **可选只读后台服务 `ZephIndexSvc`**：Everything 安全模型，直读 NTFS MFT / USN Journal 并以扁平连续内存结构常驻，仅暴露带本地用户 ACL 校验的只读命名管道（不联网、不渲染、不跑脚本）。
  2. **Everything IPC 自动桥接**：检测到本机运行 Everything 1.5a / 1.4 时零拷贝复用索引；遇高权限 UIPI 拦截自动静默降级。
  3. **内置普通权限全盘索引（`file_index.zidx`）**：免管理员多线程扫描 + `ReadDirectoryChangesW` 增量同步 + 只读 `mmap` + `memchr` SIMD 跳扫 + 4 核分块并发检索。
- **极速应用启动**
  - 自动扫描开始菜单/桌面 `.lnk` 快捷方式、`PATH` 工具与微软商店 UWP 应用，支持汉字拼音首字母（如 `wx` → 微信、`jsq` → 计算器、`vsc` → Visual Studio Code）与 SQLite **Frecency** 频率近期加权排序。
- **实时数学计算与多维换算**
  - 兼容 `1+1=`、中文全角运算符 `（12＋8）×3＝`、进制字面量 `0xff + 1`；「计算」模式下整数结果自动展开十六进制 / 二进制 / 八进制卡片；内置单位换算（`1024 mb to gb`、`100 px to rem`）与离线缓存汇率换算（`72 usd to cny`）。
- **离线词典 + 双轨在线翻译**
  - **离线词典**：外置 `mmap` 压缩 `ZDCT` 词库，单词 0 ms 离线秒出音标与释义。
  - **双轨在线翻译**：默认 `auto` 模式下，未配置 API Key 自动走免 Key 免费公共翻译接口（MyMemory）；导入 API Key 后自动切换至云端大模型（OpenAI 兼容 / DeepL），密钥加密存放在 **Windows 凭据管理器**，绝不明文落盘。
- **隐私优先剪贴板历史与闪念速记**
  - 零轮询 `WM_CLIPBOARDUPDATE` 监听，支持纯文本、颜色色值（渲染真实色块）、文件路径与原生 WIC 缩放图片缩略图。
  - 严格遵守密码管理器敏感标记（`ExcludeClipboardContentFromMonitorProcessing`、`CanIncludeInClipboardHistory`、`Clipboard Viewer Ignore`）与排除进程黑名单，命中自动静默丢弃。
  - **闪念速记**：切到「速记」或输入 `n `，回车附带时间戳直接追加写入 `Inbox.md`（可指向 Obsidian 等任意 Markdown 文件）。
- **无黑框自定义脚本引擎**
  - 放入 `scripts/` 目录的 `.ps1`、`.bat`、`.cmd`、`.py`、`.exe` 自动注册为搜索指令；全程 `CREATE_NO_WINDOW` 无黑框、UTF-8/GBK 自动解码防中文乱码、Windows Job Object 超时回收防僵尸进程，支持内嵌面板预览输出。
- **全屏游戏 / 视频免打扰**
  - 检测前台窗口进入独占或无边框全屏时自动临时注销热键与常驻胶囊，既不弹窗也不吞游戏按键；双屏独立判定，退出全屏无缝恢复，并支持放行白名单。

---

## 安装与使用

前往 [**GitHub Releases**](https://github.com/lijianqiao/ZephBar/releases) 下载对应版本：

| 分发形态 | 适用场景 | 说明 |
| :--- | :--- | :--- |
| **`ZephBar-vX.Y.Z-windows-x64-setup.exe`** | 常规安装（推荐） | 默认免管理员当前用户安装，安装包、桌面/开始菜单快捷方式、系统托盘与系统“已安装的应用”列表全部统一使用 ZephBar 图标，支持一键干净卸载。 |
| **`ZephBar-vX.Y.Z-windows-x64-portable.zip`** | 绿色便携 / U 盘随身 | 解压即用，内含空 `portable` 哨兵文件，配置、索引与数据库全部保存在同级 `data/` 目录，零系统残留。 |

可通过随版附带的 `SHA256SUMS.txt` 校验文件完整性：

```powershell
Get-FileHash .\ZephBar-v0.1.0-windows-x64-setup.exe -Algorithm SHA256
```

---

## 快捷键与模式前缀

| 快捷键 / 前缀 | 功能说明 |
| :--- | :--- |
| `Alt + Space` | 在当前鼠标所在显示器顶部居中呼出 / 隐藏 ZephBar |
| `Ctrl + Shift + V` | 一键直达剪贴板历史流 |
| `Ctrl + 1` ~ `Ctrl + 5` | 一键切换顶部 5 枚模式胶囊：**搜索 · 计算 · 翻译 · 指令 · 速记** |
| `←` / `→`（输入框为空时） | 左右轮换切换顶部 5 枚模式胶囊 |
| `↑` / `↓` / `PgUp` / `PgDn` / 鼠标滚轮 | 上下选择与滚动浏览候选列表（最多展示 30 条） |
| `Tab` / `Ctrl + Enter` | 展开二级动作菜单（定位文件夹、复制路径、管理员运行、置顶、全文预览） |
| `Esc` | 分级返回（二级动作 / 预览 / 设置 → 主搜索条 → 隐藏窗口） |
| `f 关键词` / `dir 关键词` | 仅搜索文件 / 仅搜索文件夹 |
| `calc 表达式` | 进入独立计算模式（整数自动展开 Hex / Bin / Oct） |
| `tr 文本` / `fy 文本` | 词典查词或 300 ms 防抖中英长句互译 |
| `> 指令` / `cmd 指令` | 搜索执行内置指令（`settings`、`reindex`、`inbox`、`config`）与自定义脚本 |
| `cc 关键词` | 模糊过滤剪贴板历史 |
| `n 闪念内容` | 附带时间戳快速追加至 `Inbox.md` |

---

## 自定义脚本协议

将脚本放进 `%APPDATA%\ZephBar\scripts\`（便携模式下为 `data/user/scripts/`），在前 20 行注释中可选声明元数据（兼容 `#`、`REM`、`::`、`//`）：

```powershell
# @zeph.title 刷新 DNS 并查看本机 IP
# @zeph.mode inline
# @zeph.args false
# @zeph.confirm false
ipconfig /flushdns
ipconfig | Select-String "IPv4"
```

---

## 数据目录与隐私边界

ZephBar 将轻体量纯文本资产与高频大体积缓存严格分离，方便云盘同步且避免数据库锁死：

| 目录类型 | 标准默认路径 | 存放内容 |
| :--- | :--- | :--- |
| **引导指针** | `%APPDATA%\ZephBar\bootstrap.toml` | 自定义目录重定向路径指针 |
| **用户数据（适合云同步）** | `%APPDATA%\ZephBar\` | `config.toml`、`scripts/`、`Inbox.md` |
| **本地缓存与索引（留本地盘）** | `%LOCALAPPDATA%\ZephBar\` | `index/file_index.zidx`、`clipboard/history.db`、`clipboard/images/`、`dict/en_zh.zdict`、`logs/zephbar.log` |

- 两类目录均可在原生设置中心（输入 `settings` 回车）一键安全迁移至 D 盘或网盘，迁移过程校验完整性且保留旧目录防误删。
- 在线翻译 API Key 经 **Windows 凭据管理器（DPAPI）** 加密保存，运行日志自动脱敏 `Bearer` / `DeepL-Auth-Key` / `sk-*` 令牌。

---

## 从源码构建与 GitHub 自动发版

### 环境要求

- Windows 10（1903+）或 Windows 11（x64）
- [Rust](https://rustup.rs/) stable 工具链（`edition = "2024"`）+ MSVC Build Tools 与 Windows SDK（`build.rs` 会自动定位 `rc.exe` 并将 `assets/zephbar.ico` 与版本信息嵌入 `ZephBar.exe`）
- *（可选，本地打安装包时）* [Inno Setup 6](https://jrsoftware.org/isinfo.php)

### 常用构建与验证命令

```powershell
# 代码格式与严格静态检查
cargo fmt --check
cargo clippy --all-targets -- -D warnings

# 运行全量 Release 单元测试
cargo test --release

# 编译单文件优化版 Release（约 2.0 MB）
cargo build --release
```

### 使用 GitHub Actions 自动发版

仓库已内置 [`.github/workflows/release.yml`](.github/workflows/release.yml)。只需在本地打上版本标签并推送，GitHub Actions 就会自动执行格式检查、严格 Clippy、全量测试、编译带图标的 `ZephBar.exe`、打包 `setup.exe` 安装包与 `portable.zip` 绿色版、生成 `SHA256SUMS.txt` 并发布到 **GitHub Releases**：

```powershell
git tag v0.1.0
git push origin v0.1.0
```

也可以在 **GitHub → Actions → Release Windows Build → Run workflow** 手动触发一次云端预构建并下载安装包验证（不创建正式 Release）。

---

## 目录结构

```text
ZephBar/
├── .github/workflows/release.yml   # Windows 自动构建与 GitHub Release 工作流
├── assets/
│   ├── zephbar.svg                 # 液态玻璃源矢量图标
│   ├── zephbar.ico                 # 多分辨率 Windows 图标（16/24/32/48/64/256px）
│   └── zephbar.rc                  # Win32 PE 图标与 VERSIONINFO 资源定义
├── installer/
│   └── ZephBar.iss                 # Inno Setup 6 安装包脚本（默认免管理员安装）
├── build.rs                        # 零依赖 rc.exe 编译期资源嵌入脚本
└── src/
    ├── main.rs                     # 双入口分发（主程序 / --service / 服务安装卸载）
    ├── app.rs                      # 主事件循环、Search Worker 与有界 IO 池
    ├── core/                       # 纯 Safe Rust 业务引擎（路由、模糊匹配、计算、文件、翻译、脚本）
    ├── ui/                         # 阻尼弹簧物理引擎、布局几何、输入与状态机
    ├── storage/                    # 路径引导迁移、热重载 TOML、SQLite WAL、脱敏日志
    ├── ipc/                        # 定长前缀二进制 IPC 协议
    ├── service/                    # 可选只读 ZephIndexSvc（NTFS MFT / USN Journal）
    └── platform/                   # 唯一 unsafe 边界（Win32 / DirectComposition / Direct2D / IMM32 / WIC / WinHTTP）
```

---

## 开源协议

本项目基于 [MIT License](./LICENSE) 开源。
