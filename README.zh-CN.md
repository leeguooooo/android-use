# android-use：面向 AI Agent 的 Rust Android 自动化工具

[English](README.md) · [下载已发布版本](https://github.com/leeguooooo/android-use/releases) · [实测记录](docs/measurements/README.md)

**读一次屏幕，一批完成后续操作，控制真实 Android 手机。**

android-use 提供 CLI 和 MCP 接口，供 Claude Code、Codex 和其他 AI Agent 读取屏幕、点击、输入、滑动、启动应用和检查结果。Rust 处理控制协议与连接，无障碍后端通过 JNI 调用 Android API。

已发布的 ADB 后端和开发预览版无障碍后端使用同一套接口。无障碍后端走 Wi-Fi TLS。ARM64 APK 已随 [GitHub Release](https://github.com/leeguooooo/android-use/releases/latest) 提供下载，无障碍后端仍处于开发预览阶段。

**怎么选**　已有 ADB 环境，直接看[安装与接入](#安装与接入)。想在 ARM64 手机上试用 Wi-Fi 配对，再下载下方的预览版 APK。

### 手机直接安装

[下载 ARM64 配套 APK](https://github.com/leeguooooo/android-use/releases/latest/download/android-use-phone-arm64.apk)，或用手机扫描下方公开下载码。二维码不含配对信息。

![下载配套应用](docs/companion-download.svg)

也可以在单独的终端运行 `android-use pair --download-qr`，只显示公开的 APK 链接和二维码。无需先配对，已有配对不会改变。请勿拍摄 `pair --host` 输出的私密 JSON。

小米 MIUI 或 HyperOS 如有提示，可临时允许浏览器安装未知应用，安装后关闭该权限。只使用官方发布包。电脑局域网地址变化后，先运行 `android-use doctor`。停止旧服务，运行 `android-use pair --host 新地址 --replace`，在手机上更新配对信息，再启动服务。旧配对会失效，请勿分享命令输出。

## 性能与速度

已知步骤可以和等待条件合并成一次调用，减少 Agent 反复读屏、逐步发指令的往返。接口返回可访问节点和紧凑文本，支持增量变化；需要看画面时再取截图。

2026-10-13，Samsung SM-A155M、Android 16，固定脚本、不含模型调用：

| 测量 | 结果 | 条件与证据 |
|---|---:|---|
| 可访问屏幕读取 | 中位数 **55.07 ms**，12 个样本 | 本地 ADB 适配器、USB，[原始数据](docs/measurements/bench-results.json) |
| 点击计数器、等待精确标签、独立检查 | 中位数 **676.51 ms**，10/10 通过 | 合成测试 App、USB，[原始数据](docs/measurements/bench-results.json) |
| 设置 → 连接 → 蓝牙 | 中位数 **3.58 秒**，10/10 通过 | 无障碍预览版、Wi-Fi，[原始数据](docs/measurements/accessibility/settings-bluetooth.json) |
| MCP 四步蓝牙导航返回的文本 | **1,625 字节** | v0.1.1 发布归档单次样本；完整 JSON-RPC 为 5,349 字节，[原始记录](docs/measurements/release-mcp-results.json) |

读屏耗时、任务耗时和返回字节数分别衡量不同内容。这里没有模型耗时或 token 测量，也没有与竞品的受控对照，不能据此宣传“比某工具快几倍”。蓝牙持续扫描时，任务已完成，但 `settled:false` 仍是正确状态。

## 安装与接入

已发布的 ADB 版本：

```sh
curl -fsSL https://raw.githubusercontent.com/leeguooooo/android-use/main/install.sh | sh
android-use doctor
android-use connect
android-use elements
```

需要 Android platform-tools，并在手机上授权 USB 调试。Windows 使用仓库的 `install.ps1`。无障碍预览版需要构建 ARM64 APK 和带对应命令的 CLI，再配对；完整步骤见 [无障碍后端安装说明](README.md#accessibility-companion-development)。上面的安装器下载已发布版本，不代表已经包含开发预览功能。

任意支持 MCP 的客户端都可以配置：

```json
{"mcpServers":{"android-use":{"command":"android-use","args":["mcp"]}}}
```

只想盯着屏幕看时，用 `android-use elements --observe`。它不占用控制权，其他会话可以同时操作这台手机，返回里带 `observed:true`。0.6.3 及更早的 daemon 会忽略这个选项，不带该字段，并照常占用控制权。

Agent 技能可通过 `npx skills add leeguooooo/android-use --skill android-use` 安装。先读 `phone_status`，确认 `drivable:true` 后操作；已知步骤尽量用一个 `phone_run_steps` 批次。

## 同时管理多台手机

每台手机用独立的实例名和端口。命名实例保留原来的默认连接，前台运行的 `serve` 也支持这两个参数。

```sh
android-use doctor
android-use connect --serial SERIAL_A --instance pixel --port 44324
android-use connect --serial SERIAL_B --instance tablet --port 44325
android-use instances
android-use status --instance pixel
```

连接配置有变化时重启 MCP。用 `phone_instances` 查询已配置的守护进程，不占控制权。尚未启动服务的本机设备用 `doctor` 查。`available:true` 仅表示服务有响应。操作前还要核对设备、`drivable`、`owner`、`human_handoff` 和 `released`。旧版本缺少的信息显示为 null。

每次操作都要带上同一个实例名。旁观可向 `phone_elements` 传 `{"instance":"pixel","observe":true}`，结束操作时向 `phone_release` 传 `{"instance":"pixel"}`。省略实例名只会使用默认连接。名称错误时直接拒绝。要停止指定服务，用 `android-use disconnect --instance pixel`。

跨电脑时，在远端 `lab` 启动实例，保持服务只监听回环地址。本机执行 `ssh -N -L 127.0.0.1:45324:127.0.0.1:44324 lab`。用安全通道将远端 `~/.android-use/instances/pixel.json` 复制到本机私有目录 `~/.android-use/instances/lab/pixel.json`，只把文件中的 `url` 改为 `http://127.0.0.1:45324`。文件含设备令牌，只允许本人读写（Unix 权限 600），不要发到聊天或提交到仓库。主机名和实例名用 1 到 64 个英文字母、数字、下划线或连字符。重启 MCP 后，每次传 `instance:"lab/pixel"`。远端流程跳过本机 ADB 预检，显式请求本机预检、日志采集或录屏会被拒绝。

## 常见问题

### 无障碍后端怎么连接？

通过 Wi-Fi TLS 控制已配对的手机。默认安装流程临时用一次 ADB 安装、授权和配对；手动安装 APK 并开启无障碍的路径也存在，但未完成无设置授权场景的真机验收。已发布的 ADB 后端使用 USB 调试。

### 比 Appium、UIAutomator 或截图式 Agent 快吗？

目前没有受控对照支持这个结论。已有读屏和任务的具体耗时，可以用于复测；合并已知步骤能减少工具调用往返，最终速度还取决于模型和任务。ADB 后端本身使用固定版本的 UIAutomator 库与自研适配器。

### 断线后会自动重发点击或输入吗？

不会。无法确认的操作返回 `unknown`，需要重新读取屏幕检查结果。无障碍预览版已验证同一个 MCP 进程连续重连 5 次并保留授权。

### 目前支持哪些设备？

适配器最低目标是 Android 8/API 26；无障碍截图要求 Android 11/API 30，首版 APK 是 ARM64。真机覆盖 Samsung SM-A155M、Android 16。重启、锁屏、深度后台冻结和其他厂商机型尚未完成验收。

## 区分同名应用

通过已授权的 ADB 执行 `android-use adb apps` 列出应用，或用 `android-use adb package com.example.app` 查看单个应用。省略包名时使用守护进程报告的前台应用。结果包含本地化应用名、包名、版本、安装及更新时间和进程状态。请按包名区分同名应用，进程存在不能证明应用在前台。

主用户环境会临时复制内置查询程序到手机，调用 PackageManager 后清理，不安装 APK。设备限制读取时，应用名可能为空，查看 `metadata_warning` 或 `missing_labels`。

## 手动传回剪贴板文字

`android-use adb clipboard get` 通过已授权的 ADB 反向端口，在手机浏览器打开一次性本机页面。请自行粘贴并核对文字，再点确认发送。终端会显示最多 64 KiB 的文字。不要粘贴密码、验证码或私钥。取消、Ctrl+C 或 90 秒超时都会结束传输。不会后台读取剪贴板，仅无障碍连接不可用。

### 怎么旁观或人工接管一台手机？

给 `phone_elements` 或 `phone_screenshot` 传 `observe:true`，可以看完整元素树或 PNG 截图，不会占用设备、续租或改动快照历史。对应的接口是 `GET /agent/observe/elements` 和 `GET /agent/observe/screenshot`。旧守护进程返回 404 时，请先升级。改用普通读取可能占用设备。

用户明确要求接管时，调用 `phone_mode`，传目标 `instance` 和 `{"mode":"human","confirm":true}`。等当前批次执行完、接管成功后再操作手机。守护进程会清除原租约，拒绝所有会话的自动输入，包括发起接管的会话。状态会显示 `human_handoff:true`、`released:true`、`drivable:false` 和接管者的 `owner`。接管只约束通过这一个守护进程发出的命令，交还或守护进程退出后结束。

交还时用同一会话对原实例调用 `phone_mode`，传 `{"mode":"agent","confirm":true}`。重新读屏后再开始下一步。HTTP 调用向目标守护进程的 `POST /agent/mode` 发送同样的 JSON。原 MCP 会话已退出时，可把状态里的接管者标签填入 `X-Phone-Owner`。HTTP 接口都需要守护进程的访问令牌，标签只用于协调已获授权的调用方。
