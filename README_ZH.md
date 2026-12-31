# Antigravity Tools 🚀
> Antigravity 账号管理桌面应用与本地 AI API 网关。

<div align="center">
  <img src="public/icon.png" width="100" height="100" alt="Antigravity Tools Logo">
  <h3>Antigravity Tools</h3>
  <p>集中管理账号、路由请求，并通过本地网关连接 AI 客户端。</p>

  <p>
    <a href="https://github.com/lbjlaq/Antigravity-Manager/releases">
      <img src="https://img.shields.io/github/v/release/lbjlaq/Antigravity-Manager?color=blue&style=flat-square" alt="GitHub release">
    </a>
    <a href="https://github.com/lbjlaq/Antigravity-Manager">
      <img src="https://img.shields.io/github/v/tag/lbjlaq/Antigravity-Manager?style=flat-square" alt="Version">
    </a>
    <img src="https://img.shields.io/badge/Tauri-v2-orange?style=flat-square" alt="Tauri">
    <img src="https://img.shields.io/badge/Backend-Rust-red?style=flat-square" alt="Rust">
    <img src="https://img.shields.io/badge/Frontend-React-61DAFB?style=flat-square" alt="React">
    <a href="https://github.com/sponsors/lbjlaq">
      <img src="https://img.shields.io/github/sponsors/lbjlaq?style=flat-square&logo=githubsponsors&logoColor=white&color=ea4aaa&label=Sponsor" alt="GitHub Sponsors">
    </a>
    <img src="https://img.shields.io/badge/License-CC--BY--NC--SA--4.0-lightgrey?style=flat-square" alt="License">
  </p>

  <a href="https://trendshift.io/repositories/18224?utm_source=repository-badge&utm_medium=badge&utm_campaign=badge-repository-18224" target="_blank" rel="noopener noreferrer">
    <img src="https://trendshift.io/api/badge/repositories/18224" alt="lbjlaq/Antigravity-Manager | Trendshift" width="250" height="55"/>
  </a>

  <p>
    <a href="#功能简介">功能简介</a> •
    <a href="#界面截图">界面截图</a> •
    <a href="#技术架构">技术架构</a> •
    <a href="#安装指南">安装指南</a> •
    <a href="#快速接入示例">快速接入</a>
  </p>

  <p>
    <strong>简体中文</strong> | 
    <a href="./README.md">English</a>
  </p>
</div>

---

Antigravity Tools 是一款桌面应用，用于管理 Antigravity 账号；它也提供本地 AI 网关，让 AI 客户端通过同一账号池发起请求。账号状态、配额路由、协议兼容和请求监控都可以在一个界面中管理。你可以在桌面使用，也可以把网关部署到服务器。

网关接收兼容的 OpenAI、Anthropic、Gemini 和智能体客户端请求，将支持的请求转换为 Antigravity/Gemini 上游格式，并通过共享的路由与安全处理流程发送。

**快速开始：**[下载最新正式版](https://github.com/lbjlaq/Antigravity-Manager/releases/latest) · [体验 Beta 预览版](https://github.com/lbjlaq/Antigravity-Manager/releases/tag/preview) · [查看安装方式](#安装指南)

## 💖 赞助商 (Sponsors)

| 赞助商 (Sponsor) | 简介 (Description) |
| :---: | :--- |
| <img src="docs/images/packycode_logo.png" width="200" alt="PackyCode Logo"> | 感谢 **PackyCode** 对本项目的赞助！PackyCode 是一家可靠高效的 API 中转服务商，提供 Claude Code、Codex、Gemini 等多种服务的中转。PackyCode 为本项目的用户提供了特别优惠：使用[此链接](https://www.packyapi.com/register?aff=Ctrler)注册，并在充值时输入 **“Ctrler”** 优惠码即可享受 **九折优惠**。 |
| <img src="docs/images/APIKEYFUN.png" width="200" alt="APIKEYFUN Logo"> | 感谢 APIKEY.FUN 赞助本项目！APIKEY.FUN 是一家专业的企业级 AI 中转站，致力于为企业和个人开发者提供稳定、高效、低成本的 AI 模型 API 接入服务。平台支持 Claude、OpenAI、Gemini 等主流热门模型，价格低至官方原价的 7%。通过本项目[专属链接](https://apikey.fan/register?aff=AntManager)注册，还可享受最高 **充值永久 95 折** 专属优惠。 |
| <img src="docs/images/claudeapilogo.png" width="200" alt="Claude API Logo"> | 感谢 **Claude API** 对本项目的支持！claudeapi.com 是一家走**官方与 AWS 渠道**接入的 **Claude API** 中转站，专注 Claude，主打高稳定、低延迟，完整支持 Claude Code。为本项目用户提供专属福利：通过[专属链接](https://console.claudeapi.com/register?source=antigravity)注册即送**免费测试额度，零门槛跑通**；充值再享 **95 折**专属优惠（联系客服）。 |
| <img src="docs/images/AICodeMirror.jpg" width="200" alt="AICodeMirror Logo"> | 感谢 AICodeMirror 赞助了本项目！AICodeMirror 提供 Claude Code / Codex / Gemini CLI 官方高稳定中转服务，支持企业级高并发、极速开票、7×24 专属技术支持。 Claude Code / Codex / Gemini 官方渠道低至 3.8 / 0.2 / 0.9 折，充值更有折上折！AICodeMirror 为 Antigravity-Manager 的用户提供了特别福利，通过[此链接](https://aicodemirror.ai/register?invitecode=MV5XUM)注册的用户，可享受首充8折，企业客户最高可享 7.5 折！ |
| <a href="https://proxylane.dev/go/ag-gh-zh"><img src="docs/images/proxylane_logo.png" width="200" alt="ProxyLane Logo"></a> | 感谢 **ProxyLane** 对本项目的赞助！ProxyLane 是内置 **代理池** 的推荐代理合作伙伴：提供独享静态住宅（ISP）IP 和动态住宅代理，支持 HTTP 与 SOCKS5，让每个 Antigravity 账号都用上自己的住宅 IP。静态 IP 每个每月 $4.90 起，不限流量，支持银行卡、PayPal 和 USDT 付款。Antigravity Tools 用户专属优惠：通过[此链接](https://proxylane.dev/go/ag-gh-zh)注册，下单时输入 **“ANTIGRAVITY20”** 优惠码即可享受 **8 折**。配置教程：[代理池：一个账号一个静态 IP](#-代理池一个账号一个静态-ip)。 |
| <a href="https://apinebula.cc/ref/c7c5b7b4ec824ed8"><img src="docs/images/apinebula_logo.png" width="200" alt="APINEBULA Logo"></a> | 感谢 **APINEBULA** 赞助本项目！APINEBULA 是银河录像局旗下的企业级 AI 聚合平台，背靠大平台资源，面向开发者、团队与企业用户提供稳定、高性价比的大模型 API 接入服务。平台聚合 Claude、GPT、Gemini 等主流满血模型，一个接口，接入全球顶尖 AI 大模型，各大模型价格低至 0.6 折起，支持企业级高并发、正式合同、对公打款与开票服务！使用[此链接](https://apinebula.cc/ref/c7c5b7b4ec824ed8)注册并在充值时填写 **“ATOOLS”** 优惠码可享**九折优惠**！ |

### ☕ 支持项目 (Support)

如果您觉得本项目对您有所帮助，欢迎通过 [GitHub Sponsors](https://github.com/sponsors/lbjlaq) 或扫码打赏支持作者！希望将您的个人头像或品牌 Logo 展示在本项目 README？欢迎在 GitHub Sponsors 选择 **README Backer（$25/月）** 或 **Silver Sponsor（$150/月）** 档位。

<p align="center">
  <a href="https://github.com/sponsors/lbjlaq" target="_blank" rel="noopener noreferrer">
    <img src="https://img.shields.io/badge/Sponsor-GitHub%20Sponsors-ea4aaa?style=for-the-badge&logo=githubsponsors&logoColor=white" alt="GitHub Sponsors" height="48" />
  </a>
  &nbsp;&nbsp;
  <a href="https://www.buymeacoffee.com/Ctrler" target="_blank" rel="noopener noreferrer">
    <img src="https://cdn.buymeacoffee.com/buttons/v2/default-green.png" alt="请我喝杯咖啡" height="48" />
  </a>
</p>

| 支付宝 (Alipay) | 微信支付 (WeChat) | Buy Me a Coffee |
| :---: | :---: | :---: |
| ![Alipay](./docs/images/donate_alipay.png) | ![WeChat](./docs/images/donate_wechat.png) | ![Coffee](./docs/images/donate_coffee.png) |

#### 支持 Daniel 的维护工作

如果你想单独感谢 [Daniel (@cubelikeplayDaniel)](https://github.com/cubelikeplayDaniel) 的维护工作，可以自愿扫码打赏。

| 支付宝 | 微信支付 |
| :---: | :---: |
| <img src="./docs/images/daniel-support-alipay.png" width="152" alt="Daniel · Alipay" /> | <img src="./docs/images/daniel-support-wechat.png" width="152" alt="Daniel · WeChat Pay" /> |

## 🚀 推荐项目 (Recommended Projects)

如果您喜欢本项目，可能也会对以下项目感兴趣：

*   **[Antigravity-Tools-LS](https://github.com/lbjlaq/Antigravity-Tools-LS)**: 专为 AI 协议设计的语言服务器 (LSP)，为您提供更智能的代码补全、诊断和协议调试体验。

## 功能简介

| 模块 | 能做什么 |
| :--- | :--- |
| **账号管理** | 通过 OAuth 添加账号或导入账号数据，查看配额与状态，整理账号池，并切换客户端使用的账号。 |
| **API 网关** | 为兼容的客户端提供 OpenAI Chat Completions、OpenAI Responses、Anthropic Messages 和 Gemini API 路由。 |
| **请求路由** | 映射客户端模型名称、筛选可用账号，并配置账号优先级与代理池行为。 |
| **运行监控** | 查看请求日志与用量统计、检查网关状态，并配置访问控制。 |
| **部署方式** | 使用桌面应用，或在 Docker、无界面 Linux/Windows 环境及 Android Termux 中运行网关。 |

网关在协议入口处进行适配，并由共享请求流水线负责路由、提示词处理和上游请求。支持情况会因端点与功能而异，请参考 [API 参考](docs/API_REFERENCE.md) 和下方接入示例。

## 界面截图

### 仪表盘

![Antigravity Tools 仪表盘：账号状态与配额概览](docs/images/readme/dashboard-zh.jpg)

### 账号管理

![Antigravity Tools 账号管理页：当前为空账号池](docs/images/readme/accounts-zh.jpg)


### 💡 使用案例 (Usage Examples)

| | |
| :---: | :---: |
| ![Claude Code 联网搜索 - 结构化来源与引文显示](docs/images/usage/claude-code-search.png) <br> Claude Code 联网搜索 | ![Cherry Studio 深度集成 - 原生回显搜索引文与来源链接](docs/images/usage/cherry-studio-citations.png) <br> Cherry Studio 深度集成 |
| ![Imagen 3 高级绘图 - 完美还原 Prompt 意境与细节](docs/images/usage/image-gen-nebula.png) <br> Imagen 3 高级绘图 | ![Kilo Code 接入 - 多账号极速轮换与模型穿透](docs/images/usage/kilo-code-integration.png) <br> Kilo Code 接入 |

## 技术架构

```mermaid
graph TD
    Client([AI 客户端]) --> Adapters[OpenAI Responses / Chat、Anthropic、Gemini 适配器]
    Adapters --> Pipeline[共享请求流水线]
    Pipeline --> Routing[模型与账号路由]
    Routing --> Upstream[Antigravity / Gemini 上游]
    Upstream --> Pipeline
    Pipeline --> Adapters
    Adapters --> Client
```

## 安装指南

### 选项 A: 终端安装 (推荐)

#### 跨平台一键安装脚本

自动检测操作系统、架构和包管理器，一条命令完成下载与安装。

**Linux / macOS:**
```bash
curl -fsSL https://raw.githubusercontent.com/lbjlaq/Antigravity-Manager/main/install.sh | bash
```

**Windows (PowerShell):**
```powershell
irm https://raw.githubusercontent.com/lbjlaq/Antigravity-Manager/main/install.ps1 | iex
```

> **支持的格式**: Linux (`.deb` / `.rpm` / `.AppImage`) | macOS (`.dmg`) | Windows (NSIS `.exe`)
>
> **高级用法**: 安装指定版本 `curl -fsSL https://raw.githubusercontent.com/lbjlaq/Antigravity-Manager/main/install.sh | bash -s -- --version 4.6.8`，预览模式 `curl -fsSL https://raw.githubusercontent.com/lbjlaq/Antigravity-Manager/main/install.sh | bash -s -- --dry-run`

#### macOS - Homebrew
如果您已安装 [Homebrew](https://brew.sh/)，也可以通过以下命令安装：

```bash
# 1. 订阅本仓库的 Tap
brew tap lbjlaq/antigravity-manager https://github.com/lbjlaq/Antigravity-Manager

# 2. 安装应用
brew install --cask antigravity-tools
```

#### Arch Linux
您可以选择通过一键安装脚本或 Homebrew 进行安装：

**方式 1：一键安装脚本 (推荐)**
```bash
curl -sSL https://raw.githubusercontent.com/lbjlaq/Antigravity-Manager/main/deploy/arch/install.sh | bash
```

**方式 2：通过 Homebrew** (如果您已安装 [Linuxbrew](https://sh.brew.sh/))
```bash
brew tap lbjlaq/antigravity-manager https://github.com/lbjlaq/Antigravity-Manager
brew install --cask antigravity-tools
```

#### 其他 Linux 发行版
安装后会自动将 AppImage 添加到二进制路径并配置可执行权限。

### 选项 B: 手动下载
前往 [GitHub Releases](https://github.com/lbjlaq/Antigravity-Manager/releases) 下载对应系统的包：
*   **macOS**: `.dmg` (支持 Apple Silicon & Intel)
*   **Windows**: `.msi` 或 便携版 `.zip`
*   **Linux**: `.deb` 或 `AppImage`

### 选项 C: Docker 部署 (推荐用于 NAS/服务器)
如果您希望在容器化环境中运行，我们提供了原生的 Docker 镜像。该镜像内置了对 v4.0.2 原生 Headless 架构的支持，可自动托管前端静态资源，并通过浏览器直接进行管理。

#### 方式 1: 直接运行 (推荐)
- **API_KEY**: 必填。用于所有协议的 AI 请求鉴权。
- **WEB_PASSWORD**: 可选。用于管理后台登录。若不设置则默认使用 API_KEY。

```bash
docker run -d --name antigravity-manager \
  -p 8045:8045 \
  -e API_KEY=sk-your-api-key \
  -e WEB_PASSWORD=your-login-password \
  -e ABV_MAX_BODY_SIZE=104857600 \
  -v ~/.antigravity_tools:/root/.antigravity_tools \
  lbjlaq/antigravity-manager:latest

# 忘记密钥？执行 docker logs antigravity-manager 或 grep -E '"api_key"|"admin_password"' ~/.antigravity_tools/gui_config.json
```

### 选项 D: Android Termux 原生无容器部署 (ARM64 纯后端)
针对 Android 用户与轻量部署场景（例如搭配 SillyTavern / Lumiverse 作为本地 API 代理），我们提供了原生的 `aarch64-linux-android` (Bionic libc) 无界面构建，无需安装 Debian PRoot 或 Docker：

```bash
# 一键安装至 Termux ($PREFIX/bin/antigravity-server)
curl -sSL https://raw.githubusercontent.com/lbjlaq/Antigravity-Manager/main/scripts/install-termux.sh | bash

# 运行方式 1: 标准启动（支持手机浏览器访问 Web UI 进行可视化管理）
antigravity-server

# 运行方式 2: 纯代理极简模式（完全关闭 Web 界面以极致省电 / 防局域网扫描）
antigravity-server --no-web
```

### 选项 E: Linux / Windows 服务器原生 Headless 部署
针对专用服务器，每个版本都会发布独立的 Headless 安装包，内含对应平台的原生 `antigravity-server` 二进制与 Web UI 资源（`dist/`）。一键安装脚本仅下载并解压，不会安装桌面 GUI：

```bash
# Linux（自动识别 x86_64 / aarch64）
curl -fsSL https://raw.githubusercontent.com/lbjlaq/Antigravity-Manager/main/scripts/install-headless.sh | bash
```

```powershell
# Windows x64 (PowerShell)
irm https://raw.githubusercontent.com/lbjlaq/Antigravity-Manager/main/scripts/install-headless.ps1 | iex
```

#### 安装脚本参数

**Linux（`install-headless.sh`）**——在命令前以环境变量设置：

| 变量 | 说明 | 默认值 |
|---|---|---|
| `INSTALL_DIR` | **安装目录**，`antigravity-server` 与 `dist/` 放置于此 | `$HOME/.local/antigravity-server` |
| `VERSION` | 要安装的版本（如 `5.0.4`，带不带 `v` 均可） | 最新 release |
| `DRY_RUN` | 设为 `1` 时只打印操作、不实际执行 | `0` |
| `REPO` | 源仓库（fork 时可覆盖） | `lbjlaq/Antigravity-Manager` |
| `GITHUB_MIRROR` | 下载代理前缀，如 `https://gh-proxy.org/` | 直连 GitHub |
| `ASSET_DIR` | 本地资产目录（离线测试用，跳过下载） | 空 |

> 镜像仅作用于归档下载，不代理 GitHub API。若因 API 限流导致版本探测失败，请显式传入 `VERSION=x.y.z`。

示例——自定义安装路径与指定版本：

```bash
curl -fsSL https://raw.githubusercontent.com/lbjlaq/Antigravity-Manager/main/scripts/install-headless.sh \
  | INSTALL_DIR=/opt/antigravity-server VERSION=5.0.4 bash
```

**Windows（`install-headless.ps1`）**——以 PowerShell 参数传入：

| 参数 | 说明 | 默认值 |
|---|---|---|
| `-InstallDir` | **安装目录**，`antigravity-server.exe` 与 `dist\` 放置于此 | `$env:LOCALAPPDATA\AntigravityServer` |
| `-Version` | 要安装的版本（如 `5.0.4`） | 最新 release |
| `-DryRun` | 只打印操作、不实际执行 | 关 |
| `-Repo` | 源仓库（fork 时可覆盖） | `lbjlaq/Antigravity-Manager` |
| `-GithubMirror` | 下载代理前缀，如 `https://gh-proxy.org/` | 直连 GitHub |
| `-AssetDir` | 本地资产目录（离线测试用） | 空 |

`irm ... | iex` 管道形式无法传参。若需指定版本或安装路径，请以 scriptblock 方式调用：

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/lbjlaq/Antigravity-Manager/main/scripts/install-headless.ps1))) -InstallDir "$env:LOCALAPPDATA\AntigravityServer" -Version 5.0.4
```

两个安装脚本都会把二进制与 `dist/` 同级放在安装目录下，布局如下：

```
<INSTALL_DIR>/
  antigravity-server(.exe)
  dist/
  VERSION
```

启动服务（headless 默认绑定 `0.0.0.0:8045`，生产环境请设置 `ABV_API_KEY`，仅本机访问可加 `ABV_BIND_LOCAL_ONLY=1`）：

```bash
ABV_API_KEY='your-key' ./antigravity-server -p 8045
```

> [!NOTE]
> headless 二进制链接了 GTK/WebKit，Debian/Ubuntu 需先安装运行库：
> `sudo apt-get install -y libgtk-3-0 libwebkit2gtk-4.1-0 libjavascriptcoregtk-4.1-0 libsoup-3.0-0 libgdk-pixbuf-2.0-0`
> （用 `ldd antigravity-server | grep 'not found'` 校验，应无输出）。

> [!NOTE]
> 安装脚本仅下载与解压文件，**不会**注册任何系统服务。进程管理请使用 systemd / NSSM / 任务计划程序。

> [!TIP]
> **🧪 Beta / 预览版镜像拉取**：
> 若需使用最新的 Beta 预发布特性，请直接指定对应的 Beta 版本 Tag（预发布版本独立发布，不会覆盖 `latest` 稳定版标签）：
> ```bash
> # 拉取指定 Beta 预发布版本 (可在 Docker Hub 查看所有可用版本)
> docker pull lbjlaq/antigravity-manager:v4.8.2-beta.0
> 
> # 运行 Beta 容器
> docker run -d --name antigravity-manager-beta \
>   -p 8045:8045 \
>   -e API_KEY=sk-your-api-key \
>   -e WEB_PASSWORD=your-login-password \
>   -e ABV_MAX_BODY_SIZE=104857600 \
>   -v ~/.antigravity_tools:/root/.antigravity_tools \
>   lbjlaq/antigravity-manager:v4.8.2-beta.0
> ```
> 查看所有已发布的 Beta 镜像：[Docker Hub Tags](https://hub.docker.com/r/lbjlaq/antigravity-manager/tags)；若需直接运行未发版 Tag 的最新 `beta` 分支源码，可在本地直接构建：`docker build -t lbjlaq/antigravity-manager:beta -f docker/Dockerfile .`。

#### 🔐 鉴权逻辑说明
*   **场景 A：仅设置了 `API_KEY`**
    - **Web 登录**：使用 `API_KEY` 进入后台。
    - **API 调用**：使用 `API_KEY` 进行 AI 请求鉴权。
*   **场景 B：同时设置了 `API_KEY` 和 `WEB_PASSWORD` (推荐)**
    - **Web 登录**：**必须**使用 `WEB_PASSWORD`，使用 API Key 将被拒绝（更安全）。
    - **API 调用**：统一使用 `API_KEY`。这样您可以将 API Key 分发给成员，而保留密码仅供管理员使用。

#### 🆙 旧版本升级指引
如果您是从 v4.0.1 及更早版本升级，系统默认未设置 `WEB_PASSWORD`。您可以通过以下任一方式设置：
1.  **Web UI 界面 (推荐)**：使用原有 `API_KEY` 登录后，在 **API 反代设置** 页面手动设置并保存。新密码将持久化存储在 `gui_config.json` 中。
2.  **环境变量 (Docker)**：在启动容器时增加 `-e WEB_PASSWORD=您的新密码`。**注意：环境变量具有最高优先级，将覆盖 UI 中的任何修改。**
3.  **配置文件 (持久化)**：直接修改 `~/.antigravity_tools/gui_config.json`，在 `proxy` 对象中修改或添加 `"admin_password": "您的新密码"` 字段。
    - *注：`WEB_PASSWORD` 是环境变量名，`admin_password` 是配置文件中的 JSON 键名。*

> [!TIP]
> **密码优先级逻辑 (Priority)**:
> - **第一优先级 (环境变量)**: `ABV_WEB_PASSWORD` 或 `WEB_PASSWORD`。只要设置了环境变量，系统将始终使用它。
> - **第二优先级 (配置文件)**: `gui_config.json` 中的 `admin_password` 字段。UI 的“保存”操作会更新此值。
> - **保底回退 (向后兼容)**: 若上述均未设置，则回退使用 `API_KEY` 作为登录密码。

#### 方式 2: 使用 Docker Compose
1. 进入项目的 `docker` 目录并启动服务：
```bash
cd docker
docker compose up -d
```
> **日志轮转**: Compose 默认将 JSON 日志限制为单文件 `100m`、保留 `3` 个文件，避免日志无限增长。
> **访问地址**: `http://localhost:8045` (管理后台) | `http://localhost:8045/v1` (API Base)
> **系统要求**:
> - **内存**: 建议 **1GB** (最小 256MB)。
> - **持久化**: 需挂载 `/root/.antigravity_tools` 以保存数据。
> - **架构**: 支持 x86_64 和 ARM64。
> **详情见**: [Docker 部署指南 (docker)](./docker/README.md)

<details>
<summary><b>🛠️ 常见问题排查 (Troubleshooting) - 点击展开</b></summary>

#### macOS 提示“应用已损坏，无法打开”？
由于 macOS 的安全机制，非 App Store 下载的应用可能会触发此提示。您可以按照以下步骤快速修复：

1.  **命令行修复** (推荐):
    打开终端，执行以下命令：
    ```bash
    sudo xattr -rd com.apple.quarantine "/Applications/Antigravity Tools.app"
    ```
2.  **Homebrew 安装优势**:
    现在通过 Homebrew (`brew install --cask antigravity-tools`) 安装时，系统会在安装末尾自动执行清理属性的操作，**真正实现开箱即用**。

#### Linux 窗口全黑 / 透明框？
在 niri、Hyprland、Sway 等合成器上，旧版本会因为会话里总有 `DISPLAY` 而强制走 X11，WebKit 主界面可能全黑。请更新到包含该修复的版本；或临时：

```bash
env WEBKIT_DISABLE_DMABUF_RENDERER=1 ANTIGRAVITY_FORCE_WAYLAND=1 antigravity-tools
```

- `ANTIGRAVITY_FORCE_WAYLAND=1`: 保持原生 Wayland（不强制切 X11）
- `ANTIGRAVITY_FORCE_X11=1`: 仍需走 X11 时强制启用
- `WEBKIT_DISABLE_DMABUF_RENDERER=1`: 禁用 WebKit DMA-BUF 渲染器

</details>

## 快速接入示例

### 🔐 OAuth 授权流程（添加账号）
1. 打开“Accounts / 账号” → “添加账号” → “OAuth”。
2. 弹窗会在点击按钮前预生成授权链接；点击链接即可复制到系统剪贴板，然后用你希望的浏览器打开并完成授权。
3. 授权完成后浏览器会打开本地回调页并显示“✅ 授权成功!”。
4. 应用会自动继续完成授权并保存账号；如未自动完成，可点击“我已授权，继续”手动完成。

> 提示：授权链接包含一次性回调端口，请始终使用弹窗里生成的最新链接；如果授权时应用未运行或弹窗已关闭，浏览器可能会提示 `localhost refused connection`。

### 🌐 代理池：一个账号一个静态 IP

多个账号共用同一个出口 IP，或从机房 IP 登录，更容易被关联和风控。Antigravity Tools 可以在 **设置 → 代理设置 → 代理池** 中为每个账号绑定独立代理。

1. **为每个账号准备一个代理。** 推荐合作伙伴：[ProxyLane](https://proxylane.dev/go/ag-docs-zh)（优惠码 `ANTIGRAVITY20`，8 折）。
   - **静态住宅（ISP）IP**：租期内始终是同一个住宅 IP，适合长期养号。一个账号一个 IP，每月 $4.90 起，不限流量。
   - **动态住宅**：按 GB 计费；为每个账号使用独立的粘性会话（最长 72 小时，会话到期或 IP 掉线后换来的新 IP 仍在同一城市）。
2. **导入。** 点击 **导入**，每行粘贴一个代理。支持的格式：

   ```text
   socks5://user:pass@203.0.113.10:1080
   http://user:pass@203.0.113.11:8080
   https://user:pass@203.0.113.13:8443
   203.0.113.12:8080:user:pass
   ```

   带协议的 `http://`、`https://`、`socks5://` 和 `socks5h://` 地址会保留原协议；无协议的条目使用导入窗口所选类型（默认 HTTP）。自签 TLS 证书可在代理编辑窗口启用 **跳过 TLS 证书校验**；这也会关闭该代理所访问目标网站的证书校验。动态住宅为每个账号单独开一个会话，例如：

   ```text
   http://USER_c_US_city_Chicago_s_acc01_ttl_72h:PASS@us.gw.proxylane.dev:10000
   http://USER_c_US_city_Chicago_s_acc02_ttl_72h:PASS@us.gw.proxylane.dev:10000
   ```

3. **一个 IP 只给一个账号。** 编辑每个代理，把 **最大账号数** 设为 `1`，然后打开 **绑定**（🔗），把每个账号绑定到对应代理。绑定关系保存在 `proxy_pool.account_bindings` 中，重启后依然有效。
4. **启用并检测。** 打开代理池开关，点击 **全量检测**，可用的代理会显示延迟。

### 如何接入 JeikCode? (推荐)
[JeikCode](https://github.com/jeikl/JeikCode) 是由本项目核心维护者深度打造的现代终端 AI Coding Agent 工具，原生深度兼容本网关，实现 **95%+ 的超高 KV-Cache 缓存命中率**与深度思维链支持。
1. **界面一键同步（最推荐）**：
   - 打开 Antigravity-Manager 并开启 **API 反代** 服务。
   - 切换至 **`>_ Agent工具一键配置`** 标签页。
   - 在首个 **JeikCode** 卡片选择默认模型（如 `gemini-3.8-flash-high`），点击 **`🔄 立即同步配置`**。
   - 终端直接运行 `jeikcode` 即可运行 TUI，**强烈推荐在终端输入 `/webui` 即可打开精美的网页端，开箱即用，享受更棒的可视化编程体验！**
2. **环境变量临时接入**：
```bash
export ANTHROPIC_BASE_URL="http://127.0.0.1:8045"
export ANTHROPIC_API_KEY="sk-antigravity"
jeikcode --model claude-sonnet-4-6
```
> 更多高级配置与排查指南参见：[JeikCode 接入 Antigravity-Manager 指南](./docs/jeikcode_integration.md)

### 如何接入 Claude Code CLI?
> **客户端推荐版本说明**：
> - **稳定生产推荐**：`Claude Code v2.1.28x`（流完成校验相对宽松，网络抖动下鲁棒性最高）；
> - **最新版本支持**：`Claude Code v2.1.293 ~ v2.1.295`（须配合部署包含断流防挂起与保活优化的网关版本，详见 [排查诊断文档](./docs/CLAUDE_CODE_STREAM_DIAGNOSIS.md)）。
> 
> 安装指定稳定版本示例：`npm install -g @anthropic-ai/claude-code@2.1.284`

1.  启动 Antigravity，并在“API 反代”页面开启服务。
2.  在终端执行：
```bash
export ANTHROPIC_API_KEY="sk-antigravity"
export ANTHROPIC_BASE_URL="http://127.0.0.1:8045"
claude
```

### 终端原生切号工具 (`at` / `antigravity-tools`) 使用说明
Antigravity 内置原生轻量级 CLI 切号套件，专为终端开发者打造，支持秒级轮换系统 Keychain 账号，并可在切换后自动接续 `agy` 交互式会话：

```bash
# 1. 查看所有账号列表、当前激活指示符 (👉) 与状态
at list

# 2. 查看当前在 agy CLI (Keychain)、IDE 分别生效的账号邮箱
at current

# 3. 切换账号 (支持序号、邮箱完整或前缀、账号别名)
at switch 2                      # 切到序号 #2 的账号
at switch work@gmail.com         # 按邮箱切号
at switch work                   # 按邮箱前缀模糊切号
at switch "工作号"               # 按账号别名切号
at switch                        # 无参自动环形轮换 (Round-Robin) 至下一可用账号

# 4. 切号并自动接续 agy 会话 (恢复上一次问答上下文)
at switch 2 -c                   # -c 等价于 --continue
```

### 如何接入 OpenCode?
1.  进入 **API 反代**页面 → **外部 Providers** → 点击 **OpenCode Sync** 卡片。
2.  点击 **Sync** 按钮，将自动生成 `~/.config/opencode/opencode.json` 配置文件：
    - 创建独立 provider `antigravity-manager`（不覆盖 google/anthropic 原生配置）
    - 可选：勾选 **Sync accounts** 导出 `antigravity-accounts.json`（plugin-compatible v3 格式），供 OpenCode 插件直接导入
3.  点击 **Clear Config** 可一键清除 Manager 配置并清理 legacy 残留；点击 **Restore** 可从备份恢复。
4.  Windows 用户路径为 `C:\Users\<用户名>\.config\opencode\`（与 `~/.config/opencode` 规则一致）。

**快速验证命令：**
```bash
# 测试 antigravity-manager provider（支持 --variant）
opencode run "test" --model antigravity-manager/claude-sonnet-4-5-thinking --variant high

# 若已安装 opencode-antigravity-auth 插件，验证 google provider 仍可独立工作
opencode run "test" --model google/antigravity-claude-sonnet-4-5-thinking --variant max
```

### 如何接入 Kilo Code?
1.  **协议选择**: 建议优先使用 **Gemini 协议**。
2.  **Base URL**: 填写 `http://127.0.0.1:8045`。
3.  **注意**: 
    - **OpenAI 协议限制**: Kilo Code 在使用 OpenAI 模式时，其请求路径会叠加产生 `/v1/chat/completions/responses` 这种非标准路径，导致 Antigravity 返回 404。因此请务必填入 Base URL 后选择 Gemini 模式。
    - **模型映射**: Kilo Code 中的模型名称可能与 Antigravity 默认设置不一致，如遇到无法连接，请在“模型映射”页面设置自定义映射，并查看**日志文件**进行调试。

### 如何在 Python 中使用?
```python
import openai

client = openai.OpenAI(
    api_key="sk-antigravity",
    base_url="http://127.0.0.1:8045/v1"
)

response = client.chat.completions.create(
    model="gemini-3-flash",
    messages=[{"role": "user", "content": "你好，请自我介绍"}]
)
print(response.choices[0].message.content)
```

### 如何使用图片生成 (Imagen 3)?

#### 方式一：OpenAI Images API (推荐)
```python
import openai

client = openai.OpenAI(
    api_key="sk-antigravity",
    base_url="http://127.0.0.1:8045/v1"
)

# 生成图片
response = client.images.generate(
    model="gemini-3-pro-image",
    prompt="一座未来主义风格的城市，赛博朋克，霓虹灯",
    size="1920x1080",      # 支持任意 WIDTHxHEIGHT 格式，自动计算宽高比
    quality="hd",          # "standard" | "hd" | "medium"
    n=1,
    response_format="b64_json"
)

# 保存图片
import base64
image_data = base64.b64decode(response.data[0].b64_json)
with open("output.png", "wb") as f:
    f.write(image_data)
```

**支持的参数**：
- **`size`**: 任意 `WIDTHxHEIGHT` 格式（如 `1280x720`, `1024x1024`, `1920x1080`），自动计算并映射到标准宽高比（21:9, 16:9, 9:16, 4:3, 3:4, 1:1）
- **`quality`**: 
  - `"hd"` → 4K 分辨率（高质量）
  - `"medium"` → 2K 分辨率（中等质量）
  - `"standard"` → 默认分辨率（标准质量）
- **`n`**: 生成图片数量（1-10）
- **`response_format`**: `"b64_json"` 或 `"url"`（Data URI）

<details>
<summary><b>🎨 展开查看更多图片调用方式与参数映射规则 (Chat API / 模型后缀 / Cherry Studio)</b></summary>

#### 方式二：Chat API + 参数设置 (✨ 新增)

**所有协议**（OpenAI、Claude）的 Chat API 现在都支持直接传递 `size` 和 `quality` 参数：

```python
# OpenAI Chat API
response = client.chat.completions.create(
    model="gemini-3-pro-image",
    size="1920x1080",      # ✅ 支持任意 WIDTHxHEIGHT 格式
    quality="hd",          # ✅ "standard" | "hd" | "medium"
    messages=[{"role": "user", "content": "一座未来主义风格的城市"}]
)
```

```bash
# Claude Messages API
curl -X POST http://127.0.0.1:8045/v1/messages \
  -H "Content-Type: application/json" \
  -H "x-api-key: sk-antigravity" \
  -d '{
    "model": "gemini-3-pro-image",
    "size": "1280x720",
    "quality": "hd",
    "messages": [{"role": "user", "content": "一只可爱的猫咪"}]
  }'
```

**参数优先级**: `imageSize` 参数 > `quality` 参数 > 模型后缀

**✨ 新增 `imageSize` 参数支持**:

除了 `quality` 参数外，现在还支持直接使用 Gemini 原生的 `imageSize` 参数:

```python
# 使用 imageSize 参数(最高优先级)
response = client.chat.completions.create(
    model="gemini-3-pro-image",
    size="16:9",           # 宽高比
    imageSize="4K",        # ✨ 直接指定分辨率: "1K" | "2K" | "4K"
    messages=[{"role": "user", "content": "一座未来主义风格的城市"}]
)
```

```bash
# Claude Messages API 也支持 imageSize
curl -X POST http://127.0.0.1:8045/v1/messages \
  -H "Content-Type: application/json" \
  -H "x-api-key: sk-antigravity" \
  -d '{
    "model": "gemini-3-pro-image",
    "size": "1280x720",
    "imageSize": "4K",
    "messages": [{"role": "user", "content": "一只可爱的猫咪"}]
  }'
```

**参数说明**:
- **`imageSize`**: 直接指定分辨率 (`"1K"` / `"2K"` / `"4K"`)
- **`quality`**: 通过质量等级推断分辨率 (`"standard"` → 1K, `"medium"` → 2K, `"hd"` → 4K)
- **优先级**: 如果同时指定 `imageSize` 和 `quality`，系统会优先使用 `imageSize`

#### 方式三：Chat 接口 + 模型后缀
```python
response = client.chat.completions.create(
    model="gemini-3-pro-image-16-9-4k",  # 格式：gemini-3-pro-image-[比例]-[质量]
    messages=[{"role": "user", "content": "一座未来主义风格的城市"}]
)
```

**模型后缀说明**：
- **宽高比**: `-16-9`, `-9-16`, `-4-3`, `-3-4`, `-21-9`, `-1-1`
- **质量**: `-4k` (4K), `-2k` (2K), 不加后缀（标准）
- **示例**: `gemini-3-pro-image-16-9-4k` → 16:9 比例 + 4K 分辨率

#### 方式四：Cherry Studio 等客户端设置
在支持 OpenAI 协议的客户端（如 Cherry Studio）中，可以通过**模型设置**页面配置图片生成参数：

1. **进入模型设置**：选择 `gemini-3-pro-image` 模型
2. **配置参数**：
   - **Size (尺寸)**: 输入任意 `WIDTHxHEIGHT` 格式（如 `1920x1080`, `1024x1024`）
   - **Quality (质量)**: 选择 `standard` / `hd` / `medium`
   - **Number (数量)**: 设置生成图片数量（1-10）
3. **发送请求**：直接在对话框中输入图片描述即可

**参数映射规则**：
- `size: "1920x1080"` → 自动计算为 `16:9` 宽高比
- `quality: "hd"` → 映射为 `4K` 分辨率
- `quality: "medium"` → 映射为 `2K` 分辨率

</details>

## 📝 更新日志

> 最新版本 **v5.0.3**（2026-11-06）：配额归因治理与调度内核重构——网关内部限流判据收敛至 `policy::is_internal_gateway_exhaustion` 单一权威源（根除占全量 5xx 92.6% 的 503 归因污染），新增 403 封禁专用归因 `account_forbidden`；将「上游告知的配额耗尽」与自适应熔断彻底解耦（熔断关闭时仍能锁定 `QuotaExhausted` 账号），重试循环引入 `attempted_accounts` 账号排除防反复锤击，并将配额过滤前置于优先级收敛以消除 0 配额高优账号饥饿全池的优先级倒置死锁 (Fixes #3838, #3841, PR #3845)；蹬额度模式由暴力禁用重构为最高调度优先级竞争，保住 Prompt Cache 并自动外溢并发流量 (PR #3840)；超时契约解除 135s/160s 硬截断，首字基准恢复 180s、多模态上限 270s、全局预算统一下沉 pipeline，Codex / Legacy 流式收敛至统一生命周期并补齐思考期自适应跃迁 (Fixes #3816, #3821, Ref #3763)；模型路由确立自定义映射最高优先级、旧版模型硬下线与先映射后判定、号池自适应暗路由与上游物理模型统一收敛至 `X-Upstream-Model` (Fixes #2065, Ref #3764, #3769, #3815)；多模态坏图 400 就地自愈与指纹黑名单、保鲜滑窗默认开启、Responses 协议日志脱敏与视觉 Token 估算 (Fixes #3758, #3824, #3756)；提示词清洗分轨保护用户正文、CTF 策略自适应剥离与 Gzip 入站解压 (Fixes #3764, #3781)；GCP Vertex AI 企业账号与 Project ID 一键获取、Antigravity IDE 2.6.0+ 三级双写切号与进程身份收敛、账号删除一致性、Web/Docker OAuth 与更新设置修复、DeepSeek Harness 一键同步 (Fixes #3823, #3829, #3806, #3802, #3754)；Linux 远程桌面保活、macOS Mini 视窗主线程调度、界面与字体缩放及托盘交互优化 (Fixes #3752, #3757, #3744)；工具签名缓存写入放大治理与 Token 双视角 + TTFT 统计、QoS 死锁修复 (PR #3765, PR #3774, Fixes #3810, #3749)；多智能体根会话归一化与凭据级强粘性、3P 幽灵配额治理 (Fixes #3789, #3809)。

👉 **[查看完整更新日志 CHANGELOG.md →](CHANGELOG.md)**

<details>
<summary><b>👥 核心贡献者 (Contributors) - 点击展开</b></summary>

<a href="https://github.com/lbjlaq"><img src="https://github.com/lbjlaq.png" width="50px" style="border-radius: 50%;" alt="lbjlaq"/></a>
<a href="https://github.com/jeikl"><img src="https://github.com/jeikl.png" width="50px" style="border-radius: 50%;" alt="jeikl"/></a>
<a href="https://github.com/cubelikeplayDaniel"><img src="https://github.com/cubelikeplayDaniel.png" width="50px" style="border-radius: 50%;" alt="cubelikeplayDaniel"/></a>
<a href="https://github.com/diannaaav"><img src="https://github.com/diannaaav.png" width="50px" style="border-radius: 50%;" alt="diannaaav"/></a>
<a href="https://github.com/XinXin622"><img src="https://github.com/XinXin622.png" width="50px" style="border-radius: 50%;" alt="XinXin622"/></a>
<a href="https://github.com/llsenyue"><img src="https://github.com/llsenyue.png" width="50px" style="border-radius: 50%;" alt="llsenyue"/></a>
<a href="https://github.com/salacoste"><img src="https://github.com/salacoste.png" width="50px" style="border-radius: 50%;" alt="salacoste"/></a>
<a href="https://github.com/84hero"><img src="https://github.com/84hero.png" width="50px" style="border-radius: 50%;" alt="84hero"/></a>
<a href="https://github.com/karasungur"><img src="https://github.com/karasungur.png" width="50px" style="border-radius: 50%;" alt="karasungur"/></a>
<a href="https://github.com/marovole"><img src="https://github.com/marovole.png" width="50px" style="border-radius: 50%;" alt="marovole"/></a>
<a href="https://github.com/wanglei8888"><img src="https://github.com/wanglei8888.png" width="50px" style="border-radius: 50%;" alt="wanglei8888"/></a>
<a href="https://github.com/yinjianhong22-design"><img src="https://github.com/yinjianhong22-design.png" width="50px" style="border-radius: 50%;" alt="yinjianhong22-design"/></a>
<a href="https://github.com/Mag1cFall"><img src="https://github.com/Mag1cFall.png" width="50px" style="border-radius: 50%;" alt="Mag1cFall"/></a>
<a href="https://github.com/AmbitionsXXXV"><img src="https://github.com/AmbitionsXXXV.png" width="50px" style="border-radius: 50%;" alt="AmbitionsXXXV"/></a>
<a href="https://github.com/fishheadwithchili"><img src="https://github.com/fishheadwithchili.png" width="50px" style="border-radius: 50%;" alt="fishheadwithchili"/></a>
<a href="https://github.com/ThanhNguyxn"><img src="https://github.com/ThanhNguyxn.png" width="50px" style="border-radius: 50%;" alt="ThanhNguyxn"/></a>
<a href="https://github.com/Stranmor"><img src="https://github.com/Stranmor.png" width="50px" style="border-radius: 50%;" alt="Stranmor"/></a>
<a href="https://github.com/Jint8888"><img src="https://github.com/Jint8888.png" width="50px" style="border-radius: 50%;" alt="Jint8888"/></a>
<a href="https://github.com/0-don"><img src="https://github.com/0-don.png" width="50px" style="border-radius: 50%;" alt="0-don"/></a>
<a href="https://github.com/dlukt"><img src="https://github.com/dlukt.png" width="50px" style="border-radius: 50%;" alt="dlukt"/></a>
<a href="https://github.com/Silviovespoli"><img src="https://github.com/Silviovespoli.png" width="50px" style="border-radius: 50%;" alt="Silviovespoli"/></a>
<a href="https://github.com/i-smile"><img src="https://github.com/i-smile.png" width="50px" style="border-radius: 50%;" alt="i-smile"/></a>
<a href="https://github.com/jalen0x"><img src="https://github.com/jalen0x.png" width="50px" style="border-radius: 50%;" alt="jalen0x"/></a>
<a href="https://linux.do/u/wendavid"><img src="https://linux.do/user_avatar/linux.do/wendavid/48/122218_2.png" width="50px" style="border-radius: 50%;" alt="wendavid"/></a>
<a href="https://github.com/byte-sunlight"><img src="https://github.com/byte-sunlight.png" width="50px" style="border-radius: 50%;" alt="byte-sunlight"/></a>
<a href="https://github.com/jlcodes99"><img src="https://github.com/jlcodes99.png" width="50px" style="border-radius: 50%;" alt="jlcodes99"/></a>
<a href="https://github.com/Vucius"><img src="https://github.com/Vucius.png" width="50px" style="border-radius: 50%;" alt="Vucius"/></a>
<a href="https://github.com/Koshikai"><img src="https://github.com/Koshikai.png" width="50px" style="border-radius: 50%;" alt="Koshikai"/></a>
<a href="https://github.com/hakanyalitekin"><img src="https://github.com/hakanyalitekin.png" width="50px" style="border-radius: 50%;" alt="hakanyalitekin"/></a>
<a href="https://github.com/Gok-tug"><img src="https://github.com/Gok-tug.png" width="50px" style="border-radius: 50%;" alt="Gok-tug"/></a>
<a href="https://github.com/johngbl"><img src="https://github.com/johngbl.png" width="50px" style="border-radius: 50%;" alt="johngbl"/></a>

感谢所有为本项目付出汗水与智慧的开发者。

</details>

<details>
<summary><b>🤝 鸣谢项目 (Special Thanks) - 点击展开</b></summary>

本项目在开发过程中参考或借鉴了以下优秀开源项目的思路或代码，排名不分先后：

*   [learn-claude-code](https://github.com/shareAI-lab/learn-claude-code)
*   [Practical-Guide-to-Context-Engineering](https://github.com/WakeUp-Jin/Practical-Guide-to-Context-Engineering)
*   [CLIProxyAPI](https://github.com/router-for-me/CLIProxyAPI)
*   [OmniRoute](https://github.com/diegosouzapw/OmniRoute)
*   [antigravity-claude-proxy](https://github.com/badrisnarayanan/antigravity-claude-proxy)
*   [aistudio-gemini-proxy](https://github.com/zhongruichen/aistudio-gemini-proxy)
*   [gcli2api](https://github.com/su-kaka/gcli2api)
*   [agent-vibes](https://github.com/funny-vibes/agent-vibes)

</details>

*   **版权许可**: 基于 **CC BY-NC-SA 4.0** 许可，**严禁任何形式的商业行为**。
*   **安全声明**: 账号元数据与 OAuth 令牌以明文 JSON 文件形式保存在本地应用数据目录中，运行数据保存在本地 SQLite 数据库中；令牌当前未在落盘时加密。除非开启同步功能，否则数据不会离开您的设备。

---

<div align="center">
  <p>如果您觉得这个工具有所帮助，欢迎在 GitHub 上点一个 ⭐️</p>
  <p>Copyright © 2024-2026 Antigravity Team.</p>
</div>
