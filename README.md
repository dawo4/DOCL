<p align="center">
  <img src="docs/banner.png" alt="DOCL · Minecraft Java 版启动器" width="100%">
</p>

<h1 align="center">DOCL</h1>

<p align="center">Minecraft Java 版启动器 · 把联机、下载、整合包都装进一个启动器。</p>

Minecraft 第三方启动器，面向 Windows，采用 Tauri 2 + Vue 3 + Rust 构建。

界面为浅色木纹玻璃风，中文优先，强调「装得上、跑得起来、出问题能看懂」：下载、启动、联机、诊断都在一个窗口里完成。

> 本项目与 Mojang Studios / Microsoft 无关，不包含任何游戏本体文件。使用前需拥有正版 Minecraft 账号。

## 功能

- **版本管理**：原版与 Forge / NeoForge / Fabric / Quilt 安装，逐版本覆盖内存、Java、窗口、JVM 参数、启动前命令；支持目录隔离与多游戏目录切换；「自动安装」页可原地更新 / 移除加载器、升级 Minecraft 并迁移 mods 与存档
- **下载中心**：游戏版本、加载器、整合包、资源包、光影、数据包，支持 BMCLAPI 与官方源切换、并发下载；链接下载支持断点续传、多连接分块，开启智能识别后可按当前实例解析 Modrinth / CurseForge 项目页并一键安装，另可选 BT / 磁力下载与独立限速
- **社区资源**：Modrinth / CurseForge 搜索与筛选，按当前实例的游戏版本与加载器过滤；模组更新检查与批量撤销，依赖检查与缺失前置一键补装
- **多人游戏**：联机大厅、局域网房间发现、服务器状态 ping、一键开服与服务器管理；本地服务端支持世界备份与还原、插件管理、客户端 Mod 一致性校验、异常退出自动重启与崩溃日志、导出可分发的服务端包
- **皮肤**：账号皮肤与披风切换、本地皮肤库、内置皮肤编辑器（含 64x64 与旧版 64x32，披风支持 3D 预览与绘制）
- **实例内容**：模组 / 资源包 / 光影 / 存档 / 截图 / 投影文件管理，模组启用禁用、拖入导入；投影支持元数据、文件夹管理、列表 / 卡片视图、内嵌预览图、3D 预览与材料清单、重复检测、一键安装 Litematica
- **诊断与反馈**：崩溃报告解析与处置建议、启动日志抽屉、Java 运行时检测；联机、更新等失败可一键生成带环境信息的反馈内容
- **整合包**：导入 CurseForge / Modrinth / 通用 ZIP 与 Prism 实例，导出为 ZIP 与 `.mrpack`；可选保留中文版本目录
- **存档种子预览**：解析 `level.dat` 读取真实种子，一键跳转在线种子地图
- **设置中心**：改完即生效并自动保存，支持多套配色、内置底图、毛玻璃与动效开关，配置可导入导出备份
- **快捷操作**：`Ctrl/Cmd + K` 命令面板，搜索并跳转到任意页面或实例
- **自动更新**：默认读取 jsDelivr 更新清单，有新版本时提示，可切换 GitHub 原地址或自定义清单；下载完整安装包后安装

## 下载

前往 [Releases](https://github.com/dawo4/DOCL/releases) 下载：

- 安装版：`DOCL_x.y.z_x64-setup.exe`，按当前用户安装，无需管理员权限
- 便携版：`DOCL_x.y.z_portable.zip`，解压即用

安装包暂未做代码签名，Windows SmartScreen 可能提示「已保护你的电脑」，点击「更多信息」后选择「仍要运行」即可。

系统要求：Windows 10 1809 及以上，需 WebView2 运行时（Windows 11 已内置）。

## 自动更新

客户端默认使用国内加速清单，策略为「有新版本时提示」。在「设置 → 更新」中可切换清单来源（jsDelivr / GitHub 原地址 / 自定义地址）与更新策略（自动下载 / 仅提示 / 关闭）。

清单为 JSON，格式如下（`portable_url` 可选）：

```json
{
  "version": "1.0.0",
  "url": "https://example.com/DOCL_1.0.0_x64-setup.exe",
  "portable_url": "https://example.com/DOCL_1.0.0_portable.zip",
  "notes": "本次更新内容"
}
```

版本号逐段数值比较，高于当前版本才会提示。更新时下载完整安装包，不做差量更新。

## 从源码构建

环境要求：

- Windows 10/11
- Node.js 20+、pnpm
- Rust stable（MSVC 工具链）
- WebView2 运行时

```bash
pnpm install
pnpm tauri dev      # 开发
```

发版构建使用仓库脚本，不要直接裸跑 `pnpm tauri build`：

```powershell
powershell -ExecutionPolicy Bypass -File scripts/build-release.ps1   # 安装包，产物在 src-tauri/target/release/bundle/nsis/
powershell -ExecutionPolicy Bypass -File scripts/build-portable.ps1  # 便携包，产物在 dist-portable/
powershell -ExecutionPolicy Bypass -File scripts/purge-cdn.ps1 -Version <version>  # 推送后清 jsDelivr 缓存
```

发版时需同步修改 `package.json`、`src-tauri/Cargo.toml`、`src-tauri/tauri.conf.json`、`update.json` 四处版本号。

## 目录结构

```text
src/                   Vue 前端（视图、组件、状态、api 封装）
src-tauri/src/         Rust 后端（下载、安装、启动、联机、诊断等模块）
src-tauri/tauri.conf.json   窗口、打包、NSIS 配置
scripts/               发版构建、便携包与 CDN 缓存清理脚本
docs/changelog/        各版本详细更新日志
update.json            更新清单
sponsors.json          关于页赞助者留言墙数据
```

## 赞助本项目

DOCL 免费开源，如果它帮到了你，欢迎通过爱发电支持后续开发与维护：

- 爱发电：[https://afdian.com/a/dawo4RyOKnmjj](https://afdian.com/a/dawo4RyOKnmjj)

赞助属于自愿赞赏，不影响任何功能的免费使用。

## 许可证

[AGPL-3.0](LICENSE)。

修改后分发（包括以网络服务形式提供）需以同等许可公开源代码。
