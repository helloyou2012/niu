# niu-terminal

基于 **gpui** 的终端客户端，**内置 niubash**（bash 兼容 shell，引擎为 rubash）：一个 `niu-terminal.exe` 即可使用，无需另装 shell。Windows 为主要目标，核心在 Linux 上也可运行。

![color test](docs/screenshots/color-test.png)
![split panes](docs/screenshots/split-panes.png)

## 功能

- **颜色**：16 / 256 / 24 位真彩色（分号和冒号两种 SGR 写法）、OSC 4/10/11/12 动态改色与查询、粗体/暗淡/斜体/反色/隐藏/删除线/**闪烁（SGR 5/6）**、
  **五种下划线**（单/双/卷曲/点线/虚线）和 SGR 58 彩色下划线、OSC 8 超链接、`bold_is_bright`、
  `minimum_contrast`（WCAG 对比度，自动提亮看不清的文字）、5 套内置主题 + 自定义调色板。`niu-terminal --color-test` 查看完整图样。
- **内联图像**：**Sixel**、**iTerm2**（`OSC 1337 File=`，PNG/JPEG/GIF）、**kitty graphics**（直传、分块、zlib、PNG/RGB/RGBA、
  传输/显示/裁剪/**按图像或 placement id 删除**/查询，并回写应答）。图像和文字一样滚动、换行、被清除，不再可见的位图会被回收。
- **kitty 键盘协议**：消歧、事件类型（按下/重复/释放）、备用键（含**非拉丁布局的基础键**）、全部按键转义、关联文本、单独的修饰键事件。
- **分屏**：任意嵌套、拖动分隔条、方向键聚焦、**窗格最大化**（`[Z]`）、**窗格互换**、**旋转分割方向**、**Ctrl+Shift+拖动窗格**：拖到另一个窗格互换、拖到**标签**并入该标签、拖到 `+` 成为新标签；窗格还能移到**新窗口**或**下一个已有窗口**；新窗格继承当前目录。
- **标签页 / 窗口**：拖拽重排、中键关闭、**把标签连同运行中的会话移到新窗口**、新窗口；命令失败时标签显示 `✗`（需 shell 发 OSC 133）。
- **Shell 集成**：OSC 7 / OSC 9;9 目录跟踪（Linux 还会读 `/proc`）、OSC 133：命令结束状态 + **跳到上/下一个提示符**（Ctrl+Shift+↑/↓）。
- **字体**：自动挑选已安装的等宽字体并提示；`font.ligatures` 开关编程连字。
- **快捷键可自定义**：`[keybindings]`，`"none"` 解绑，写错有提示。
- 选区（单词/整行/矩形）、搜索、括号粘贴与多行确认、OSC 52、鼠标上报、输入法、Ctrl+点击链接、配置热重载。

![inline images](docs/screenshots/inline-images.png)
![panes](docs/screenshots/panes-zoom-swap-rotate.png)
![ligatures](docs/screenshots/ligatures.png)
![pane drag](docs/screenshots/pane-drag.png)
![pane moves](docs/screenshots/pane-moves.png)
![prompt navigation](docs/screenshots/prompt-navigation.png)

### 让 shell 报告当前目录（窗格继承 cwd 用）

Linux/macOS 不需要（会读 `/proc`）。Windows 上 niubash 需要在提示符里输出其中一种（我没有验证 niubash 是否已内置）：

```bash
PROMPT_COMMAND='printf "\e]9;9;%s\e\\" "$PWD"'                 # ConEmu / Windows Terminal 风格
PROMPT_COMMAND='printf "\e]7;file://%s%s\e\\" "$HOSTNAME" "$PWD"'  # OSC 7
```

## 结构

```
crates/niu-term   与 UI 无关的核心，可无头测试
  session snapshot keys(含 kitty) mouse keymap panes fonts config theme shell url scroll colortest
  io_loop(alacritty 事件循环的分支+数据过滤钩子) stream(sixel/iTerm2/kitty 图像、OSC 7/133) images sixel
crates/niu-app    gpui 界面：terminal_view / terminal_element / workspace / keymap
```

PTY 与 VT 解析使用 `alacritty_terminal`（Windows 走 ConPTY，要求 Windows 10 1809+）。

## 构建与命令行

需要较新的 stable Rust（gpui 0.3.0 用到了较新稳定的标准库 API）。

```
cargo test -p niu-term
cargo run --release -p niu-app -- [--color-test | --print-default-config | --config-path | --version]
```

**内置 shell**：niubash（[unixwin/niubash](https://github.com/unixwin/niubash) v1.5.8，MIT）以库的形式编译进本程序（`crates/niubash*`、`vendor/crossterm`）。同一个可执行文件有两种模式：无参数时打开终端窗口；作为 `niu` / 带 shell 参数（如 `-c`、`--niu-shell`）调用时就是 niubash 本身。每个标签页/分屏仍是各自独立的 shell 进程（终端的标准结构），只是不再需要单独的 `niu.exe`。
Windows 上窗口程序是 GUI 子系统，没有控制台，无法直接跑在 ConPTY 里，所以首次启动会在 exe 同目录（不可写则 `%LOCALAPPDATA%\niu-terminal\bin`）生成一份控制台子系统的副本 `niu.exe`（同一份代码，仅 PE 子系统标志不同），升级后自动刷新。
发行包另带 `winuxcmd/`（一整套 unix 命令，各组件许可见 `licenses/`），放在 exe 同目录即可被找到。

shell 查找顺序：`shell.program` → `NIU_SHELL` → **内置 niubash** → 程序同目录的 `niu.exe` → `PATH` → 系统 shell（界面提示）。
配置：`%APPDATA%\niu-terminal\config.toml`，首次运行生成带注释的模板。Ctrl+, 打开，Ctrl+Shift+, 热重载。

## 默认快捷键（均可在 `[keybindings]` 覆盖）

| 键 | 功能 | 键 | 功能 |
|---|---|---|---|
| Ctrl+Shift+C / V | 复制 / 粘贴 | Ctrl+Shift+D / E | 向右 / 向下分屏 |
| Ctrl+C（有选区时） | 复制，否则发送 Ctrl+C | Ctrl+Shift+W | 关闭窗格（最后一个则关标签） |
| Ctrl+Shift+F | 查找（Enter/Shift+Enter、Alt+C 大小写、Alt+R 正则、Esc） | Ctrl+Alt+方向键 | 聚焦邻近窗格 |
| Ctrl+Shift+T | 新建标签 | Ctrl+Shift+[ / ] | 上一个 / 下一个窗格 |
| Ctrl+Tab / Ctrl+Shift+Tab | 切换标签 | Ctrl+Shift+PageUp/Down | 左移 / 右移标签 |
| Ctrl+Shift+Alt+W | 关闭整个标签 | Ctrl+= / - / 0 | 缩放字体 |
| Shift+PageUp/Down | 翻页 | Ctrl+Shift+Home/End | 滚到顶 / 底 |
| Ctrl+Shift+K | 清除回滚 | Ctrl+点击 | 打开链接 |
| Ctrl+Shift+Enter | 最大化 / 还原窗格 | Ctrl+Alt+Shift+方向键 | 与相邻窗格互换 |
| Ctrl+Shift+R | 旋转分割方向 | Ctrl+Shift+N | 新窗口 |
| Ctrl+Alt+Shift+N | 当前标签移到新窗口 | Ctrl+Shift+拖动 | 移动窗格（松手到窗格 / 标签 / `+`） |
| Ctrl+Shift+↑ / ↓ | 上 / 下一个提示符 | Ctrl+Alt+Shift+P / O | 窗格移到新窗口 / 下一个窗口 |
| Shift+拖动 | 鼠标上报开启时强制选择 | | |

## 验证状态（如实说明）

| 项目 | 状态 |
|---|---|
| niu-term：101 项单元测试 + 19 项真实 PTY 集成测试（含真实程序输出 sixel、kitty 应答回写、OSC 7、位图回收、OSC 133 提示符标记） | Linux 通过 |
| niu-app 完整构建并在 Linux/X11（Xvfb + 软件 Vulkan）上**实际运行并截图**：颜色图样、三种图像协议、分屏/拖分隔条/拖标签、最大化/互换/旋转、cwd 继承、标签移到新窗口（会话仍存活）、新窗口、自定义快捷键、搜索、最小对比度、kitty 协议（真实按键）、连字开关、文字闪烁、鼠标拖拽窗格（含拖到标签、新窗口、下一个窗口）、提示符跳转 | 通过 |
| **Windows**（ConPTY、DirectX、输入法、`niu.exe`；以及 fork 的 I/O 循环在 Windows 分支上的行为） | **未运行验证**；CI 含 Windows 构建和 `pty_windows.rs` 冒烟测试 |
| 沙箱用较旧编译器 + 两个临时 feature 开关编译 gpui；正常 stable 不需要 | 说明 |

`io_loop.rs` 取自 alacritty_terminal 0.25.1 的 `event_loop.rs`（Apache-2.0），只增加了数据过滤钩子并去掉 ref-test；升级该依赖时需要对照更新。

## 仍未实现 / 限制

- **Windows 运行验证**：ConPTY、DirectX、输入法、`niu.exe`，以及 fork 的 I/O 循环在 Windows 分支的行为，我没有 Windows 环境，**全部未运行过**。
- kitty graphics 的 Unicode 占位符模式（`U=1`，需要 kitty 的 297 项变音符表，我无法保证抄写准确）、动画、z 层级（图像始终画在文字之下的单元格里）、文件/共享内存传输（出于安全拒绝）、按光标/坐标/z 值的删除。
- kitty 键盘布局备用键依赖 gpui 的 `key`/`key_char`：只有在带字符的按键上才能得到布局键；Ctrl/Alt 组合键退回 ASCII 等价键。左/右修饰键无法区分，统一按左键上报。
- 提示符标记记在行的最后一个单元格：一行被写满（超长命令换行）会覆盖该标记，窗口缩得很窄导致重排时也可能丢失。
- 窗格不能直接拖进**另一个窗口**（鼠标离开窗口后收不到事件）；请用 Ctrl+Alt+Shift+O。
- 闪烁文字通过改写 SGR 实现：同时使用 SGR 58 彩色下划线的闪烁文字，下划线会退回前景色。
- niubash 的启动参数未知，默认不传参数，可用 `shell.args` 配置。
