<p align="center">
  <img src="crates/netfacet-app/assets/NetFacet.svg" width="88" alt="">
</p>

<h1 align="center">NetFacet</h1>

<p align="center">适用于 Windows 10 / 11 x64 的开源网络流量监控工具</p>

<p align="center">
  <a href="#主要功能">主要功能</a> ·
  <a href="#构建与安装">构建与安装</a> ·
  <a href="#演示模式">演示模式</a> ·
  <a href="LICENSE">GPL-3.0-only</a>
</p>

NetFacet 按应用、进程和网络接口统计流量，单独列出代理核心的用量。后台服务随系统启动，退出客户端后仍会在本机记录流量。

## 主要功能

- **实时监控**　查看上下行速率、流量趋势和应用排行，自定义概览布局。
- **应用流量**　按应用汇总用量，也可展开查看各进程的实时速率和活动连接。
- **代理识别**　内置常见代理、VPN 和游戏加速器的识别规则，可按程序路径或文件名调整。
- **网络连接**　查看活动连接、监听端口和历史主机。接入兼容 Clash API 的本机控制器后，可追溯匹配连接的分流规则和代理链。
- **历史统计**　按小时、日、周或月回看流量，按应用、主机或网卡汇总，支持导出 CSV。
- **通知提醒**　设置每日或每月流量限额，接收新应用联网和局域网设备上下线通知。
- **防火墙**　为应用配置入站和出站规则，仅管理 Windows 防火墙中的 `NetFacet` 规则组。

> 为避免重复计算代理转发的流量，常规应用的净总量不含已识别的代理核心。物理网卡与虚拟网卡分别统计，无法确定归属的流量单独列为「未归属流量」。

## 构建与安装

构建需要 Rust 1.100.0 或更高版本、PowerShell 7 和 Visual Studio Build Tools（含 x64 MSVC 工具链及 Windows SDK）。

在仓库根目录运行[打包脚本](scripts/package.ps1)。脚本会自动下载并校验 Inno Setup。

```powershell
pwsh -NoProfile -File .\scripts\package.ps1
```

运行 `target\packages` 下的 `NetFacet-<版本号>-setup-x64.exe`。安装需要管理员权限，日常查看流量可使用普通账户。

<details>
<summary>后台服务、数据保留与卸载</summary>

- 安装程序会注册并启动 Windows 服务 `NetFacetService`。
- 历史记录保存在 `C:\ProgramData\NetFacet\data.db`，默认保留 365 天。可在「设置 → 历史与存储」中调整保留期限、备份或恢复数据库。
- 卸载会移除后台服务，保留历史数据、日志、个人偏好和已有的防火墙规则。请在卸载前停用或删除不再需要的规则。

</details>

## 演示模式

演示模式使用模拟数据，无需安装后台服务。以下命令使用独立的配置文件。

```powershell
cargo run --locked -p netfacet-app -- --demo --prefs-path target/demo-prefs.json
```

## 许可证

NetFacet 采用 [GNU General Public License v3.0](LICENSE)（仅限第 3 版）。第三方依赖的许可信息见安装目录中的 `Third-Party Notices.txt`。
