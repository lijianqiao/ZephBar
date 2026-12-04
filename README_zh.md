<div align="center">
  <img src="assets/zephbar.svg" width="112" height="112" alt="ZephBar 图标" />
  <h1>ZephBar（闪念）</h1>
  <p><strong>轻量、零延迟的 Windows 原生液态玻璃 / 灵动岛效率启动器。</strong></p>

  <p>
    <a href="https://github.com/lijianqiao/ZephBar/releases"><img src="https://img.shields.io/github/v/release/lijianqiao/ZephBar?style=flat-square&color=1A6CF5" alt="最新版本" /></a>
    <img src="https://img.shields.io/badge/平台-Windows%2010%20%2F%2011%20x64-0EA5E9?style=flat-square" alt="支持平台" />
    <img src="https://img.shields.io/badge/技术栈-Rust%20%2B%20Win32%20%2F%20Direct2D-1D4ED8?style=flat-square" alt="Rust 纯原生" />
    <img src="https://img.shields.io/badge/体积-~2.5%20MB-18B86C?style=flat-square" alt="产物体积" />
    <a href="./LICENSE"><img src="https://img.shields.io/badge/协议-MIT-64748B?style=flat-square" alt="MIT 开源协议" /></a>
  </p>

  <p>
    <a href="./README.md">English</a> · <strong>简体中文</strong>
  </p>
</div>

---

## 简介

**ZephBar（闪念）** 完全基于 **Rust + Win32 / DirectComposition / Direct2D** 原生构建，无 Electron、无 WebView2、无额外运行时。

任意界面按下 `Alt + Space`，即可从鼠标所在屏幕顶部居中展开液态玻璃指令条，完成应用启动、全盘文件搜索、计算换算、翻译识图、剪贴板回溯、格式转换、脚本运行与闪念速记。

| 指标 | 实测表现 |
| :--- | :--- |
| **Release 单文件体积（`ZephBar.exe`）** | **约 2.5 MB**（单可执行文件，零外部运行时） |
| **后台静默内存（专用工作集）** | **≤ 17 MB** |
| **后台静默 CPU 占用** | **0.0%**（隐藏即停定时器，阻塞于系统消息循环） |
| **热呼出首帧延迟** | **≤ 16 ms**（多屏 Per-Monitor DPI V2 自适应） |
| **约 300 万节点本地检索** | **10–12 ms**（SIMD + 多核分块并发 + `mmap`） |

---

## 核心功能

- **原生液态玻璃界面**：Win11 实时毛玻璃与阻尼弹簧动效（Win10 自动优雅降级），原生支持中文输入法精准跟随，点击穿透顶部微胶囊反馈不抢焦点。
- **应用启动与全盘文件秒搜**：支持中文拼音首字母/全拼与频率加权排序；三层文件引擎（可选 `ZephIndexSvc` / Everything 桥接 / 免管理员内置索引）配合布尔、通配符、正则与时间/大小/正文等结构化语法。
- **实时计算、翻译与截图 OCR**：支持表达式、全角符号、进制/单位/汇率换算；离线词典 + 免 Key / 自定义大模型在线翻译，支持 `Ctrl + V` 粘贴截图直接识图翻译（`/ocr`）。
- **隐私优先剪贴板与闪念速记**：记录文本、色块、路径与图片缩略图，自动跳过密码管理器；输入 `n ` 随时追加速记到 `Inbox.txt`（可切换 `.md`）。
- **离线格式转换与效率工具箱**：内置图片 / PDF / Office 离线格式互转（`/conv`）、自定义 `/` 指令与无黑框脚本（`scripts/`）、窗口切换（`/w`）、端口查杀（`/port`）、灵动岛倒计时（`/timer`）及常用开发/系统指令。
- **可定制与全屏免打扰**：四分栏原生配置中心（支持热键录制、语法示例点选、SHA-256 校验自动更新），全屏游戏/视频期间自动暂停热键。

---

## 安装与使用

前往 [**GitHub Releases**](https://github.com/lijianqiao/ZephBar/releases) 下载：

| 分发形态 | 适用场景 | 说明 |
| :--- | :--- | :--- |
| **`ZephBar-vX.Y.Z-windows-x64-setup.exe`** | 常规安装（推荐） | 默认免管理员当前用户安装，含快捷方式、自启选项与干净卸载。 |
| **`ZephBar-vX.Y.Z-windows-x64-portable.zip`** | 绿色便携 | 解压即用，内含 `portable` 哨兵文件，数据全部留在同级 `data/` 目录。 |

可选使用随版附带的 `SHA256SUMS.txt` 校验文件完整性：

```powershell
Get-FileHash .\ZephBar-vX.Y.Z-windows-x64-setup.exe -Algorithm SHA256
```

---

## 常用快捷键与前缀

| 快捷键 / 前缀 | 说明 |
| :--- | :--- |
| `Alt + Space` | 在鼠标所在屏幕呼出 / 隐藏 ZephBar *（可在配置页修改）* |
| `Ctrl + Shift + V` | 直达剪贴板历史 *（可在配置页修改）* |
| `Ctrl + ,` / 右上角齿轮 | 打开配置中心（常规 · 快捷键 · 搜索语法 · 引擎） |
| `Ctrl + 1` ~ `Ctrl + 5` | 切换模式：**搜索 · 计算 · 翻译 · 指令 · 速记** |
| `Ctrl + V` | 粘贴文本，或在剪贴板为截图时直接 OCR 识图翻译 |
| `Tab` / `Ctrl + Enter` | 展开二级动作菜单（定位、复制路径、格式转换、置顶等）或补全 `/` 指令 |
| `Esc` | 分级返回并隐藏 |
| `/` | 展开斜杠指令菜单（`/f`、`/dir`、`/tr`、`/ocr`、`/conv`、`/timer`、`/w`、`/port`、`/add` 等） |
| `=` / `fy ` / `f ` / `cc ` / `n ` | 快捷模式前缀（与 `/` 指令完全兼容） |

### 文件搜索语法速查

*亦可在配置中心「搜索语法」分栏点击任意示例直接试用：*

| 类型 | 示例 | 说明 |
| :--- | :--- | :--- |
| **布尔与分组** | `rust cargo` · `*.rs \| *.toml` · `!target` · `"my doc"` · `(a \| b)` | 空格为与、`|` 为或、`!` 为非，引号匹配短语 |
| **通配符与正则** | `report_*.pdf` · `log_??.txt` · `regex:^report_\d{4}` | `*` 任意字符、`?` 单字符、`regex:` 正则匹配 |
| **类型宏** | `doc:` · `img:` · `video:` · `audio:` · `zip:` · `exe:` · `folder:` | 常用扩展名快捷分组 |
| **属性与正文** | `dm:today` · `dc:last7days` · `size:>100mb` · `empty:` · `path:` · `ext:rs;py` · `content:` | 按时间、体积、路径、扩展名或文件内容筛选 |
| **修饰符与拼音** | `case:README` · `ww:main` · `pinyin:sn` / `pinyin:shannian` | 区分大小写、全字匹配、拼音首字母与全拼 |

---

## 自定义脚本

将 `.ps1` / `.bat` / `.cmd` / `.py` / `.exe` 放入 `%APPDATA%\ZephBar\scripts\`（便携模式为 `data/user/scripts/`），前 20 行可选声明元数据（支持 `#`、`REM`、`::`、`//`）：

```powershell
# @zeph.title 刷新 DNS 并查看本机 IP
# @zeph.mode inline
# @zeph.args false
# @zeph.confirm false
ipconfig /flushdns
ipconfig | Select-String "IPv4"
```

---

## 数据目录与隐私

| 目录 | 默认路径 | 说明 |
| :--- | :--- | :--- |
| **用户数据（适合云同步）** | `%APPDATA%\ZephBar\` | `config.toml`、`scripts/`、`Inbox.txt` / `.md` |
| **本地缓存与索引** | `%LOCALAPPDATA%\ZephBar\` | 索引 `.zidx`、剪贴板数据库与图片、离线词典、日志 |

- 两类目录均可在配置中心一键迁移，过程校验完整性并保留旧目录。
- 在线翻译 API Key 经 **Windows 凭据管理器（DPAPI）** 加密保存，日志自动脱敏密钥令牌。

---

## 本地编译（开发者）

环境要求：Windows 10/11 x64 + Rust stable（`edition = "2024"`）+ MSVC Build Tools / Windows SDK。

```powershell
cargo test --release
cargo build --release
```

---

## 开源协议

本项目基于 [MIT License](./LICENSE) 开源。
