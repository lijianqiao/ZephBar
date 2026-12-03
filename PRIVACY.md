# Privacy Policy / 隐私政策

**Effective Date / 生效日期:** 2026-12-04  
**Application / 应用名称:** ZephBar (闪念)  
**Developer / 开发者:** 李剑桥 (lijianqiao)  
**Repository / 开源仓库:** https://github.com/lijianqiao/ZephBar

---

## English

### 1. Summary

ZephBar is an open-source, local-first desktop launcher for Windows. **We do not operate any backend servers, and we do not collect, sell, track, or transmit your personal data, telemetry, analytics, or crash reports.**

### 2. Local Data Storage

All application data stays strictly on your own device (under `%APPDATA%\ZephBar\` and `%LOCALAPPDATA%\ZephBar\`, or `./data/` in portable mode):

- **Configuration & Custom Commands (`config.toml`)**: Stores your preferences, hotkeys, and user-defined `/` commands.
- **Quick Notes (`Inbox.txt` / `Inbox.md`)**: Stores notes you explicitly save.
- **Local File Index (`file_index.zidx`) & Usage Frequency (`history.db`)**: Stored locally to accelerate file and app search.
- **Clipboard History (`history.db` & `clipboard/images/`)**: Stored locally on your device. ZephBar respects Windows sensitive clipboard markers (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory`, `Clipboard Viewer Ignore`) and automatically ignores content copied from password managers and excluded apps. You can clear history at any time.
- **Credentials**: Optional third-party translation API keys are stored exclusively in **Windows Credential Manager (DPAPI)**, never in plaintext files, and are redacted from local diagnostic logs (`logs/zephbar.log`).

### 3. Offline-First Features (Zero Upload)

- **Screenshot OCR (`/ocr`)**: Runs 100% locally via Windows' built-in `Windows.Media.Ocr` engine. No screenshots are sent to any ZephBar server.
- **Format Converter (`/conv`)**: Image conversions, PDF merging/exporting (`Windows.Data.Pdf`), and optional local Office/WPS document exports run entirely offline on your device.

### 4. Optional External Network Requests

ZephBar only accesses the network in the following explicit, user-controlled scenarios:

1. **Online Translation**: When you actively use translation features (or screenshot translation), only the text to be translated is sent directly from your device to either:
   - The free public translation API (`api.mymemory.translated.net`) when no API key is configured, or
   - The custom cloud API endpoint you explicitly configure (e.g., OpenAI-compatible API or DeepL).
2. **Currency Exchange Rates**: Periodically fetches anonymous public exchange rate tables from `open.er-api.com` to cache offline conversions; no user data is transmitted.
3. **Web Search & Custom URL Commands**: Opens your default browser directly to the website or search engine you choose.

### 5. Contact

If you have any privacy questions or requests, please open an issue at:  
https://github.com/lijianqiao/ZephBar/issues

---

## 简体中文

### 1. 核心声明

ZephBar（闪念）是一款开源、纯本地优先的 Windows 桌面效率启动器。**开发者不运营任何后台数据收集服务器，不收集、不追踪、不上传、不出售用户的任何个人数据、使用遥测或广告标识符。**

### 2. 本地数据存储与隐私保护

应用产生的所有数据均严格保存在你的本地电脑上（标准目录 `%APPDATA%\ZephBar\` 与 `%LOCALAPPDATA%\ZephBar\`，或便携模式 `./data/` 目录），你可随时迁移、查看或删除：

- **配置文件与自定义指令（`config.toml`）**：保存你的偏好设置、热键与自定义 `/` 指令。
- **闪念速记（`Inbox.txt` / `Inbox.md`）**：保存你主动记录的文本内容。
- **全盘文件索引（`file_index.zidx`）与高频排序记忆（`history.db`）**：仅用于加速本机应用与文件检索。
- **剪贴板历史（`history.db` 与 `clipboard/images/`）**：仅存本地；ZephBar 严格遵循 Windows 敏感剪贴板标记（`ExcludeClipboardContentFromMonitorProcessing`、`CanIncludeInClipboardHistory`、`Clipboard Viewer Ignore`）及应用黑名单，自动跳过密码管理器复制的敏感内容，并支持随时一键清空。
- **密钥安全**：你可选导入的在线翻译 API Key 仅经 **Windows 凭据管理器（DPAPI）** 加密存储，绝不明文落盘，且在本地诊断日志（`logs/zephbar.log`）中自动脱敏。

### 3. 完全离线能力（零文件上传）

- **截图文字识别（`/ocr`）**：完全调用 Windows 10/11 系统自带的原生 `Windows.Media.Ocr` 引擎在本机离线完成，不会向任何服务器上传截图。
- **离线格式转换（`/conv`）**：图片互转、图片合并 PDF、PDF 导出图片（`Windows.Data.Pdf`）及调用本机 Office/WPS 导出文档均 100% 在本机离线执行，绝不上传任何用户文件。

### 4. 可选外部网络请求说明

仅在以下用户主动触发或明确配置的场景下产生直接网络请求：

1. **在线翻译**：当你主动使用文本翻译或截图翻译时，仅将待翻译文本由本机直接发送至：
   - 未配置密钥时的公开免密翻译接口（`api.mymemory.translated.net`），或
   - 你自行配置的第三方云端翻译接口（如 OpenAI 兼容模型 / DeepL）。
2. **汇率参考缓存**：后台匿名获取 `open.er-api.com` 公开汇率表并缓存到本地，不携带任何用户标识。
3. **网页搜索与自定义网址指令**：按你主动选择的网址直接调用系统默认浏览器打开。

### 5. 联系方式

如对本隐私政策有任何疑问，请通过开源仓库 Issues 联系开发者 **李剑桥 (lijianqiao)**：  
https://github.com/lijianqiao/ZephBar/issues
