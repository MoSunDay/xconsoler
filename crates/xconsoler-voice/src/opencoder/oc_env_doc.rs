//! Documentation payloads embedded into the dedicated `ior-desktop-ui` OpenCoder Env.

pub const IOR_DESKTOP_CLI_DOC: &str = "\
# `ior-desktop` — 纯 Rust 原生参考 Cua (`cua-driver`) 实现的 Linux Wayland Computer Use CLI\n\
\n\
当前会话运行在专属桌面 UI 控制环境（Env `ior-desktop-ui`）中。所有桌面状态读取、原生 AT-SPI2 无障碍控件直达、截屏与 Set-of-Marks 定位、鼠标点击/拖拽滑动/滚轮、快捷键/文本输入、单会话批量动作与 Cua JSON 工具调用均通过纯 Rust 编译的 `ior-desktop` CLI 完成（全部支持 `--json` 输出，零 Python 依赖）。\n\
\n\
## 1. 环境自检、桌面状态、工具自省与 Cua JSON 调用\n\
- 统一桌面状态快照（屏幕尺寸、当前前台窗口、全部窗口、系统托盘应用 `tray`、可选截图与 AT-SPI 控件）：\n\
  `ior-desktop state --json [--screenshot] [--grid] [--som] [--a11y]`\n\
- 环境诊断与工具自省：\n\
  `ior-desktop doctor --json` / `ior-desktop list-tools --json` / `ior-desktop describe <tool> --json`\n\
- Cua 风格 JSON 工具调用（直接传入 Cua 工具名与 JSON 参数）：\n\
  `ior-desktop call <tool> '<json>'`（如 `ior-desktop call get_screen_size '{}'`、`ior-desktop call left_click '{\"x\":960,\"y\":482}'`、`ior-desktop call hotkey '{\"keys\":[\"ctrl\",\"l\"]}'`）\n\
- 逻辑屏幕坐标系：`ior-desktop screen --json`（例如 `1920x1280`，与截屏像素和点击坐标严格 1:1）\n\
\n\
## 2. Linux AT-SPI2 无障碍树与后台直达（优先用于原生 GUI 按钮/输入框，毫秒级不抢鼠标）\n\
- 枚举交互控件并缓存引用 `e1..eN`：`ior-desktop a11y tree --interactive-only [--window <q>] --json`\n\
- 按名称/角色检索控件：`ior-desktop a11y find \"<关键词>\" [--role <r>] --json`\n\
- 后台直接触发控件（不抢鼠标指针/焦点）：`ior-desktop act <ref> [--action click] --json`\n\
- 后台直接写入文本框：`ior-desktop a11y set-text <ref> \"<文本>\" --json`\n\
- 按引用点击（screen 坐标走点击，Wayland 浮动窗自动路由 AT-SPI `act`）：`ior-desktop click --ref <ref> --json`\n\
\n\
## 3. 截屏、Set-of-Marks 标号与多模态视觉定位（用于网页、Canvas、游戏或复杂视觉界面）\n\
- **一键截屏 + 多模态理解当前状态 + 获取精确点击坐标（首选）**：\n\
  `ior-desktop see [--som] [--region x,y,w,h] [--json] \"<问题或目标控件>\"`\n\
  - 自动以 1:1 逻辑分辨率截屏并叠加 100px/200px 坐标网格标尺（`--som` 同步叠加可信 AT-SPI 标号框 `[eN]`），返回当前 UI 状态及可直接用于点击的精确逻辑坐标 `(x, y)`。\n\
  - 局部放大：`--region x,y,w,h`；保留图片：`--keep-image`；指定视觉模型：`--model <provider/model>`。\n\
- **仅保存 1:1 逻辑截图**（注意：`see` 会自动截屏，无需在 `see` 前额外调用 `screenshot`）：`ior-desktop screenshot [--grid] [--som] [--region x,y,w,h] [--out path] [--json]`\n\
\n\
## 4. 鼠标点击、拖拽滑动、滚轮、快捷键与单会话批量动作 `batch`\n\
- 单击 / 右键 / 双击 / 中键 / 三击 / 移动：\n\
  `ior-desktop click <x> <y>`、`right-click <x> <y>`、`double-click <x> <y>`、`middle-click <x> <y>`、`triple-click <x> <y>`、`move <x> <y>`\n\
- 拖拽 / 滑动与多点路径拖拽：\n\
  `ior-desktop drag <x1> <y1> <x2> <y2> [--steps 20] [--duration-ms 300]`（别名 `swipe`）\n\
  `ior-desktop drag-path <x1,y1> <x2,y2> [x3,y3 ...] [--steps 12] [--duration-ms 350]`\n\
- 滚轮滚动：`ior-desktop scroll <up|down|left|right> [steps] [--at x y]`\n\
- 快捷键与按键：`ior-desktop key <combo> ...`（别名 `hotkey`，如 `ctrl+l`、`ctrl+shift+t`、`alt+Left`、`Return`、`Page_Down`）\n\
- 输入中英文文本 / URL（默认走剪贴板粘贴避开中文输入法拦截，自动适配终端 `ctrl+shift+v` / GUI `ctrl+v`）：\n\
  `ior-desktop type [--enter] [--keys|--paste] <text>`；剪贴板：`clipboard get|set <text>`；等待：`wait <ms>`\n\
- **单会话持久化批量动作 `batch`（多步操作首选，原生支持跨步 `mouse_down`/`mouse_up` 与 `key_down`/`key_up`）**：\n\
  `ior-desktop batch --json '[{\"action\":\"click\",\"x\":400,\"y\":125},{\"action\":\"type\",\"text\":\"hello\",\"enter\":true},{\"action\":\"wait\",\"ms\":400}]'`\n\
  支持动作：`focus`/`act`/`move`/`click`/`right_click`/`double_click`/`middle_click`/`triple_click`/`mouse_down`/`mouse_up`/`drag`/`drag_path`/`scroll`/`key`/`hotkey`/`key_down`/`key_up`/`type`/`wait`。\n\
\n\
## 5. 打开应用 / 网页与前台窗口控制（严禁裸 `setsid`/`nohup` 与无头模式）\n\
- 打开网页并前置：`ior-desktop open-url --browser firefox <url>` / `open-url --browser chrome <url>`\n\
- 启动 GUI 应用并前置（若应用已打开或驻留在系统托盘，如微信/Telegram/飞书，会自动毫秒级唤醒前置，无需重复等待）：`ior-desktop launch <app> [args...]`（经 `systemd-run --user` 脱离监督器并开启 AT-SPI）\n\
- 系统托盘应用列表与一键唤醒：`ior-desktop tray [--json]`、`ior-desktop tray activate <query> [--json]`（如 `ior-desktop tray activate 微信` / `wechat`）\n\
- 窗口管理：`ior-desktop windows [--json]`、`focus <q>`（无可见窗口时自动唤醒匹配的系统托盘图标）、`minimize|maximize|unmaximize|fullscreen|close <q>`\n\
\n\
## 6. 标准 Computer Use 执行策略\n\
1. 先 `ior-desktop state --json`（或 `windows`/`focus`）确认前台窗口；\n\
2. 原生按钮/表单优先 `ior-desktop a11y find \"...\" --json` → `ior-desktop act <ref>`（毫秒级后台直达）；网页/画布/不确定位置时调 `ior-desktop see [--som] \"...\"` 获取精确 `(x, y)`；\n\
3. 连续多步交互优先合并为一条 `ior-desktop batch --json '[...]'` 降低延迟；\n\
4. 执行后用 `ior-desktop state --json` 或 `ior-desktop see` 核验结果，用简洁中文汇报。";

pub const WORKSPACE_AGENTS_MD: &str = "\
# xconsoler 桌面 UI 语音控制专属工作区（Env: `ior-desktop-ui`）\n\
\n\
你当前正运行在用户的实时 Linux 图形桌面 UI 环境中（非无头终端）。\n\
本工作区已绑定专属 OpenCoder Env `ior-desktop-ui`，并在 `Registered CLI` 中注册了参考 Cua 实现的 `ior-desktop` Computer Use CLI。\n\
\n\
- 严禁使用无头模式（如 `chrome-headless` / `--headless`）或裸 `setsid`/`nohup` 启动 GUI 应用。\n\
- 观察优先用 `ior-desktop state --json`、`ior-desktop a11y find/tree --json`（原生控件毫秒级后台直达 `act`/`set-text`）或 `ior-desktop see [--som]`（多模态 1:1 逻辑坐标定位）。\n\
- 执行多步点击/输入/快捷键/按住拖拽/滚轮时优先用 `ior-desktop batch --json '[...]'` 或单命令，最后用 `state`/`see` 核验并简洁中文汇报。\n";
