//! Built-in executable names for traffic classification and display.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProxyCore {
    pub id: &'static str,
    pub family: &'static str,
    pub display_name: &'static str,
    pub executable_names: &'static [&'static str],
    pub projects: &'static [&'static str],
    /// Whether the listed executable names participate in automatic classification.
    /// Some names also require a verified installation path layout.
    pub automatic: bool,
    pub recognition_note: Option<&'static str>,
}

const UU_EXECUTABLE: &str = "uu.exe";

pub static BUILTIN_PROXY_CORES: &[ProxyCore] = &[
    // Clash Party and Sparkle prepare the bundled Windows cores under these names.
    // https://github.com/mihomo-party-org/clash-party/blob/v2.0.5/scripts/prepare.mjs#L139-L186
    // https://github.com/xishang0128/sparkle/blob/1.26.11/scripts/prepare.ts#L107-L137
    // https://github.com/GUI-for-Cores/GUI.for.Clash/blob/v1.29.0/frontend/src/utils/helper.ts#L400-L415
    ProxyCore {
        id: "mihomo",
        family: "Clash / Mihomo",
        display_name: "Mihomo",
        executable_names: &["mihomo.exe", "mihomo-alpha.exe", "mihomo-smart.exe"],
        projects: &[
            "Mihomo",
            "Clash Meta",
            "Mihomo Smart",
            "Clash Party",
            "Mihomo Party",
            "Mihomo Purity",
            "Sparkle",
            "SparkleMe",
            "GUI.for.Clash",
            "Clash Nyanpasu",
            "v2rayN",
        ],
        automatic: true,
        recognition_note: None,
    },
    // Official Windows matrix. Only the outer ZIP name includes the release version.
    // https://github.com/MetaCubeX/mihomo/blob/v1.19.34/.github/workflows/build.yml#L66-L127
    // https://github.com/MetaCubeX/mihomo/blob/v1.19.34/.github/workflows/build.yml#L235-L249
    // Historical CGO, Go 1.20 and ARM builds: https://github.com/MetaCubeX/mihomo/releases/tag/v1.17.0
    ProxyCore {
        id: "mihomo-windows",
        family: "Clash / Mihomo",
        display_name: "Mihomo 官方 Windows 构建",
        executable_names: &[
            "mihomo-windows-386.exe",
            "mihomo-windows-amd64-compatible.exe",
            "mihomo-windows-amd64.exe",
            "mihomo-windows-amd64-v1.exe",
            "mihomo-windows-amd64-v2.exe",
            "mihomo-windows-amd64-v3.exe",
            "mihomo-windows-arm64.exe",
            "mihomo-windows-386-go120.exe",
            "mihomo-windows-amd64-v1-go120.exe",
            "mihomo-windows-amd64-v2-go120.exe",
            "mihomo-windows-amd64-v3-go120.exe",
            "mihomo-windows-386-go121.exe",
            "mihomo-windows-amd64-v1-go121.exe",
            "mihomo-windows-amd64-v2-go121.exe",
            "mihomo-windows-amd64-v3-go121.exe",
            "mihomo-windows-386-go122.exe",
            "mihomo-windows-amd64-v1-go122.exe",
            "mihomo-windows-amd64-v2-go122.exe",
            "mihomo-windows-amd64-v3-go122.exe",
            "mihomo-windows-386-go123.exe",
            "mihomo-windows-amd64-v1-go123.exe",
            "mihomo-windows-amd64-v2-go123.exe",
            "mihomo-windows-amd64-v3-go123.exe",
            "mihomo-windows-386-go124.exe",
            "mihomo-windows-amd64-v1-go124.exe",
            "mihomo-windows-amd64-v2-go124.exe",
            "mihomo-windows-amd64-v3-go124.exe",
            "mihomo-windows-386-go125.exe",
            "mihomo-windows-amd64-v1-go125.exe",
            "mihomo-windows-amd64-v2-go125.exe",
            "mihomo-windows-amd64-v3-go125.exe",
            "mihomo-windows-386-cgo.exe",
            "mihomo-windows-amd64-cgo.exe",
            "mihomo-windows-amd64-compatible-go120.exe",
            "mihomo-windows-amd64-go120.exe",
            "mihomo-windows-arm32v7.exe",
        ],
        projects: &["Mihomo", "MetaCubeX", "Clash Meta"],
        automatic: true,
        recognition_note: None,
    },
    // Windows builds from before the Mihomo rename use a dot in the executable prefix.
    // https://github.com/MetaCubeX/mihomo/blob/v1.16.0/Makefile#L124-L147
    // https://github.com/MetaCubeX/mihomo/blob/v1.16.0/.github/rename-cgo.sh#L12-L17
    ProxyCore {
        id: "clash-meta-windows",
        family: "Clash / Mihomo",
        display_name: "Clash.Meta 官方 Windows 构建",
        executable_names: &[
            "clash.meta-windows-386.exe",
            "clash.meta-windows-386-cgo.exe",
            "clash.meta-windows-amd64.exe",
            "clash.meta-windows-amd64-cgo.exe",
            "clash.meta-windows-amd64-compatible.exe",
            "clash.meta-windows-arm32v7.exe",
            "clash.meta-windows-arm64.exe",
        ],
        projects: &["Clash.Meta", "MetaCubeX", "clashN"],
        automatic: true,
        recognition_note: None,
    },
    // This fork publishes a separate Windows executable under the following basename.
    // https://github.com/TanakaLun/mihomo/releases/tag/v1.19.33-TanakaLun-166
    ProxyCore {
        id: "mihomo-tanakalun",
        family: "Clash / Mihomo",
        display_name: "Mihomo · TanakaLun",
        executable_names: &["mihomo-tun-bypass-windows-amd64.exe"],
        projects: &["Mihomo", "TanakaLun"],
        automatic: true,
        recognition_note: None,
    },
    // Clash Verge Rev bundles the current sidecars and cleans up the old names on upgrade.
    // https://github.com/clash-verge-rev/clash-verge-rev/blob/v2.5.10/src-tauri/packages/windows/installer.nsi#L575-L637
    ProxyCore {
        id: "verge-mihomo",
        family: "Clash / Mihomo",
        display_name: "Clash Verge Rev · Mihomo",
        executable_names: &[
            "verge-mihomo.exe",
            "verge-mihomo-alpha.exe",
            "clash-meta.exe",
            "clash-meta-alpha.exe",
        ],
        projects: &[
            "Clash Verge Rev",
            "Clash Verge",
            "Mihomo",
            "Clash Meta",
            "Hiddify Clash Desktop",
        ],
        automatic: true,
        recognition_note: None,
    },
    // Historical Clash builds and re-used client sidecar names share this family.
    // https://github.com/BackupTime/clash/blob/master/Makefile#L108-L131
    // https://github.com/fossabot/clash/blob/975e4c8aca8dd7c740f07a7e5cd39cef49ac73bb/Makefile#L1-L20
    // https://github.com/Zzz-IT/GoclashZ/blob/v2.0.1/core/utils/paths.go#L159-L181
    ProxyCore {
        id: "clash",
        family: "Clash / Mihomo",
        display_name: "Clash 系列内核",
        executable_names: &[
            "clash.exe",
            "clash-win64.exe",
            "clash-windows-386.exe",
            "clash-windows-amd64.exe",
            "clash-windows-amd64-v3.exe",
            "clash-windows-arm64.exe",
            "clash-windows-armv7.exe",
        ],
        projects: &[
            "Clash",
            "Clash Premium",
            "Clash Verge",
            "Clash for Windows",
            "Clash Nyanpasu",
            "clashN",
            "GoclashZ",
        ],
        automatic: true,
        recognition_note: None,
    },
    // The Go and Rust versions of FlClash use the same sidecar basename.
    // https://github.com/concord-net/FlClash/blob/v0.9.5/windows/CMakeLists.txt#L104-L128
    // https://github.com/concord-net/FlClash/releases/tag/v0.9.5-rs.2%2B1
    ProxyCore {
        id: "flclash-core",
        family: "FlClash",
        display_name: "FlClash Core",
        executable_names: &["FlClashCore.exe"],
        projects: &[
            "FlClash",
            "FlClashX",
            "FlClashSmart",
            "FlClash-RS",
            "Concord",
        ],
        automatic: true,
        recognition_note: None,
    },
    // Clash Nyanpasu maps its sidecars to these local basenames.
    // https://github.com/libnyanpasu/clash-nyanpasu/blob/v2.0.1/backend/nyanpasu-config/src/application/clash_core.rs#L41-L54
    // https://github.com/Watfaq/clash-rs/releases/tag/v0.11.0
    ProxyCore {
        id: "clash-rs",
        family: "Clash / Mihomo",
        display_name: "Clash Rust",
        executable_names: &[
            "clash-rs.exe",
            "clash-rs-alpha.exe",
            "clash-rs-aarch64-pc-windows-msvc.exe",
            "clash-rs-aarch64-pc-windows-msvc-static-crt.exe",
            "clash-rs-i686-pc-windows-msvc.exe",
            "clash-rs-i686-pc-windows-msvc-static-crt.exe",
            "clash-rs-x86_64-pc-windows-msvc.exe",
            "clash-rs-x86_64-pc-windows-msvc-static-crt.exe",
        ],
        projects: &["Clash Rust", "Clash Nyanpasu", "Watfaq"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/meow-rs/meow-rs/releases/tag/v0.31.0
    ProxyCore {
        id: "meow",
        family: "Clash / Mihomo",
        display_name: "Meow",
        executable_names: &["meow.exe", "meow-alpha.exe"],
        projects: &["Meow", "Clash Nyanpasu"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/Juwan-Hwang/Zephyr/blob/v2.6.2/apps/desktop/src-tauri/src/core/core_process.rs#L321-L326
    ProxyCore {
        id: "zephyr-mihomo",
        family: "Clash / Mihomo",
        display_name: "Zephyr · Mihomo",
        executable_names: &["zephyr-mihomo.exe"],
        projects: &["Zephyr", "Mihomo"],
        automatic: true,
        recognition_note: None,
    },
    // Clash.Mini links the Clash core inside the Windows application binary.
    // https://github.com/MetaCubeX/Clash.Mini/blob/v0.2.2/go.mod#L1-L10
    // https://github.com/MetaCubeX/Clash.Mini/blob/v0.2.2/.github/workflows/build_release_windows.yml#L89-L105
    ProxyCore {
        id: "clash-mini",
        family: "Clash / Mihomo",
        display_name: "Clash.Mini",
        executable_names: &["Clash.Mini_x64.exe", "Clash.Mini_x86.exe"],
        projects: &["Clash.Mini", "MetaCubeX"],
        automatic: true,
        recognition_note: None,
    },
    // The packaged service participates in the product's TUN operation.
    // https://github.com/KaringX/clashmi/releases/tag/v1.0.34.2003
    // https://github.com/KaringX/clashmi/issues/610
    ProxyCore {
        id: "clash-mi",
        family: "Clash / Mihomo",
        display_name: "Clash Mi",
        executable_names: &["clashmiService.exe"],
        projects: &["Clash Mi", "Mihomo"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/v2fly/v2ray-core/blob/1d5839f89560ae1fab46679f029f092511660d24/.github/workflows/release.yml
    // https://github.com/v2fly/v2ray-core/blob/v4.45.2/.github/workflows/release.yml#L110-L121
    ProxyCore {
        id: "v2ray",
        family: "V2Ray / Xray",
        display_name: "V2Ray",
        executable_names: &["v2ray.exe", "wv2ray.exe"],
        projects: &["V2Fly", "V2Ray", "SagerNet", "v2rayN"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/XTLS/Xray-core/blob/61fc41d27e4ec44d742e16100791be4884024f11/README.md
    ProxyCore {
        id: "xray",
        family: "V2Ray / Xray",
        display_name: "Xray",
        executable_names: &["xray.exe"],
        projects: &["XTLS", "Xray-core", "Mahsa", "v2rayN"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/SagerNet/sing-box/blob/v1.14.9/.github/workflows/build.yml#L612-L667
    // https://github.com/SagerNet/sing-box-for-desktop/blob/6ba25806b0744ad55d66359beb9de81ef465ba83/scripts/package.ts#L424-L435
    // https://github.com/GUI-for-Cores/GUI.for.SingBox/blob/v1.29.0/frontend/src/utils/helper.ts#L409-L422
    // https://github.com/2dust/v2rayN/blob/8c0a1875769eaaddb74dcbf8da72a95938f0c865/v2rayN/ServiceLib/Manager/CoreInfoManager.cs#L220-L235
    ProxyCore {
        id: "sing-box",
        family: "sing-box",
        display_name: "sing-box",
        executable_names: &[
            "sing-box.exe",
            "sing-box-daemon.exe",
            "sing-box-latest.exe",
            "sing-box-client.exe",
        ],
        projects: &[
            "SagerNet",
            "sing-box",
            "sing-box for Desktop",
            "GUI.for.SingBox",
            "v2rayN",
        ],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/MatsuriDayo/nekoray/blob/2.28/libs/build_go.sh#L4-L32
    // https://github.com/MatsuriDayo/nekoray/blob/3.26/libs/build_go.sh#L4-L32
    ProxyCore {
        id: "nekoray-core",
        family: "NekoRay / NekoBox",
        display_name: "NekoRay Core",
        executable_names: &["nekoray_core.exe"],
        projects: &["NekoRay", "V2Ray", "Xray"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/MatsuriDayo/nekoray/blob/4.0.1/libs/build_go.sh#L24-L27
    // https://github.com/qr243vbi/nekobox/blob/5.11.28.7/.github/workflows/build.yml#L175-L185
    ProxyCore {
        id: "nekobox-core",
        family: "NekoRay / NekoBox",
        display_name: "NekoBox Core",
        executable_names: &["nekobox_core.exe"],
        projects: &["NekoBox", "NekoRay", "NyameBox", "sing-box-extra"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/throneproj/Throne/blob/1.4.6/src/sys/windows/CoreElevation.cpp#L272-L288
    ProxyCore {
        id: "throne-core",
        family: "NekoRay / NekoBox",
        display_name: "Throne Core",
        executable_names: &["ThroneCore.exe"],
        projects: &["Throne", "NekoBox", "sing-box", "Xray"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/hiddify/hiddify-core/blob/v6.0.0/cmd/launcher/main.c#L1-L12
    // https://github.com/hiddify/hiddify-app/blob/v6.0.0/windows/CMakeLists.txt#L97-L111
    ProxyCore {
        id: "hiddify-core-engine",
        family: "Hiddify",
        display_name: "Hiddify Core Engine",
        executable_names: &["HiddifyCoreEngine.exe"],
        projects: &["Hiddify", "sing-box", "Xray"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/KaringX/karing/blob/v1.2.27.3010/lib/app/modules/proxy_cluster.dart#L181-L193
    ProxyCore {
        id: "karing-service",
        family: "Karing",
        display_name: "Karing 服务",
        executable_names: &["karingService.exe"],
        projects: &["Karing", "KaringX", "sing-box"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/clashnova-dev/ClashNova/blob/v0.1.12/scripts/prepare-sidecars.py#L53-L74
    // https://github.com/clashnova-dev/ClashNova/blob/v0.1.12/src-tauri/tauri.conf.json
    ProxyCore {
        id: "clashnova-core",
        family: "sing-box",
        display_name: "ClashNova Core",
        executable_names: &["airport-core.exe"],
        projects: &["ClashNova", "sing-box"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/HyNetworks/hysteria/releases/tag/app/v2.14.0
    // https://github.com/2dust/v2rayN/blob/8c0a1875769eaaddb74dcbf8da72a95938f0c865/v2rayN/ServiceLib/Manager/CoreInfoManager.cs#L249-L255
    ProxyCore {
        id: "hysteria",
        family: "Hysteria",
        display_name: "Hysteria",
        executable_names: &[
            "hysteria.exe",
            "hysteria-windows-386.exe",
            "hysteria-windows-amd64.exe",
            "hysteria-windows-amd64-avx.exe",
            "hysteria-windows-arm64.exe",
        ],
        projects: &["Hysteria", "Hysteria 2", "HyNetworks", "apernet", "v2rayN"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/tuic-protocol/tuic/releases/tag/tuic-client-1.0.0
    // https://github.com/tuic-protocol/tuic/releases/tag/tuic-server-1.0.0
    // https://github.com/Itsusinn/tuic/releases/tag/v2.2.0
    // https://github.com/2dust/v2rayN/blob/8c0a1875769eaaddb74dcbf8da72a95938f0c865/v2rayN/ServiceLib/Manager/CoreInfoManager.cs#L212-L218
    ProxyCore {
        id: "tuic",
        family: "TUIC",
        display_name: "TUIC",
        executable_names: &[
            "tuic.exe",
            "tuic-client.exe",
            "tuic-client-aarch64-windows.exe",
            "tuic-client-i686-windows.exe",
            "tuic-client-x86_64-windows.exe",
            "tuic-server-aarch64-windows.exe",
            "tuic-server-i686-windows.exe",
            "tuic-server-x86_64-windows.exe",
            "tuic-client-1.0.0-i686-pc-windows-msvc.exe",
            "tuic-client-1.0.0-x86_64-pc-windows-gnu.exe",
            "tuic-client-1.0.0-x86_64-pc-windows-msvc.exe",
            "tuic-server-1.0.0-i686-pc-windows-msvc.exe",
            "tuic-server-1.0.0-x86_64-pc-windows-gnu.exe",
            "tuic-server-1.0.0-x86_64-pc-windows-msvc.exe",
            "tuic-client-0.8.5-i686-windows-msvc.exe",
            "tuic-client-0.8.5-x86_64-windows-gnu.exe",
            "tuic-client-0.8.5-x86_64-windows-msvc.exe",
            "tuic-server-0.8.5-i686-windows-msvc.exe",
            "tuic-server-0.8.5-x86_64-windows-gnu.exe",
            "tuic-server-0.8.5-x86_64-windows-msvc.exe",
        ],
        projects: &["TUIC", "Itsusinn", "v2rayN"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/klzgrad/naiveproxy/releases/tag/v154.0.8037.49-5
    // https://github.com/2dust/v2rayN/blob/8c0a1875769eaaddb74dcbf8da72a95938f0c865/v2rayN/ServiceLib/Manager/CoreInfoManager.cs#L204-L210
    ProxyCore {
        id: "naiveproxy",
        family: "NaïveProxy",
        display_name: "NaïveProxy",
        executable_names: &["naive.exe", "naiveproxy.exe"],
        projects: &["NaïveProxy", "NaiveProxy", "v2rayN"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/trojan-gfw/trojan/releases/tag/v1.16.0
    ProxyCore {
        id: "trojan",
        family: "Trojan",
        display_name: "Trojan",
        executable_names: &["trojan.exe"],
        projects: &["Trojan", "trojan-gfw"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/p4gefau1t/trojan-go/releases/tag/v0.10.6
    ProxyCore {
        id: "trojan-go",
        family: "Trojan",
        display_name: "Trojan-Go",
        executable_names: &["trojan-go.exe"],
        projects: &["Trojan-Go", "Trojan"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/shadowsocks/shadowsocks-rust/blob/v1.25.0/build/build-host-release.ps1#L45-L56
    ProxyCore {
        id: "shadowsocks-rust",
        family: "Shadowsocks",
        display_name: "shadowsocks-rust",
        executable_names: &[
            "sslocal.exe",
            "ssserver.exe",
            "ssservice.exe",
            "sswinservice.exe",
        ],
        projects: &["Shadowsocks", "shadowsocks-rust"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/shadowsocks/shadowsocks-c/blob/50f1ae54f737aa66f8edba05bdbf7250ff7f8a60/src/CMakeLists.txt#L129-L149
    ProxyCore {
        id: "shadowsocks-c",
        family: "Shadowsocks",
        display_name: "shadowsocks-c",
        executable_names: &["ss-local.exe", "ss-server.exe", "ss-tunnel.exe"],
        projects: &["Shadowsocks", "shadowsocks-c", "shadowsocks-libev"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/shadowsocks/shadowsocks-windows/blob/4.4.1.0/shadowsocks-csharp/Controller/ShadowsocksController.cs#L213-L233
    // https://github.com/shadowsocks/shadowsocks-windows/releases/tag/4.4.1.0
    ProxyCore {
        id: "shadowsocks-windows",
        family: "Shadowsocks",
        display_name: "Shadowsocks for Windows",
        executable_names: &["Shadowsocks.exe"],
        projects: &["Shadowsocks", "shadowsocks-windows"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/shadowsocksrr/shadowsocksr-csharp/blob/master/README.md#L32-L36
    // https://github.com/shadowsocksrr/shadowsocksr-csharp/blob/master/shadowsocks-csharp/Controller/ShadowsocksController.cs#L426-L452
    ProxyCore {
        id: "shadowsocksr-windows",
        family: "Shadowsocks",
        display_name: "ShadowsocksR for Windows",
        executable_names: &["ShadowsocksR-dotnet4.0.exe", "ShadowsocksR-dotnet2.0.exe"],
        projects: &["ShadowsocksR", "SSR"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/enfein/mieru/blob/4ebaaae1e627c52c4433f3153ae85c2cb5eaa496/Makefile#L206-L254
    ProxyCore {
        id: "mieru",
        family: "mieru",
        display_name: "mieru",
        executable_names: &["mieru.exe"],
        projects: &["mieru"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/juicity/juicity/blob/v0.5.0/.github/workflows/seed-build.yml#L145-L149
    // https://github.com/2dust/v2rayN/blob/8c0a1875769eaaddb74dcbf8da72a95938f0c865/v2rayN/ServiceLib/Manager/CoreInfoManager.cs#L242-L247
    ProxyCore {
        id: "juicity",
        family: "Juicity",
        display_name: "Juicity",
        executable_names: &["juicity.exe", "juicity-client.exe", "juicity-server.exe"],
        projects: &["Juicity", "v2rayN"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/spongebob888/shadowquic/releases/tag/v0.4.15
    // https://github.com/spongebob888/shadowquic/blob/v0.4.15/document/clients/windows.md#L3-L25
    ProxyCore {
        id: "shadowquic",
        family: "ShadowQUIC",
        display_name: "ShadowQUIC",
        executable_names: &[
            "shadowquic.exe",
            "shadowquic-aarch64-windows.exe",
            "shadowquic-i686-windows.exe",
            "shadowquic-x86_64-windows.exe",
        ],
        projects: &["ShadowQUIC", "v2rayN", "NekoBox"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/go-gost/gost/blob/4f67518df68478379a1892ff90de11a51c479e13/install.sh#L379-L423
    ProxyCore {
        id: "gost",
        family: "GOST",
        display_name: "GOST",
        executable_names: &["gost.exe"],
        projects: &["GOST", "GO Simple Tunnel"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/txthinking/brook/releases/tag/v20270101
    // https://github.com/2dust/v2rayN/blob/8c0a1875769eaaddb74dcbf8da72a95938f0c865/v2rayN/ServiceLib/Manager/CoreInfoManager.cs#L258-L263
    ProxyCore {
        id: "brook",
        family: "Brook",
        display_name: "Brook",
        executable_names: &[
            "brook.exe",
            "brook_windows_386.exe",
            "brook_windows_amd64.exe",
            "brook_windows_arm64.exe",
        ],
        projects: &["Brook", "txthinking", "v2rayN"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/ShadowsocksR-Live/overtls/blob/v0.3.18/.github/workflows/release.yml#L86-L96
    // https://github.com/2dust/v2rayN/blob/8c0a1875769eaaddb74dcbf8da72a95938f0c865/v2rayN/ServiceLib/Manager/CoreInfoManager.cs#L267-L272
    ProxyCore {
        id: "overtls",
        family: "OverTLS",
        display_name: "OverTLS",
        executable_names: &["overtls-bin.exe", "overtls.exe"],
        projects: &["OverTLS", "v2rayN"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/nadoo/glider/blob/v0.16.4/.goreleaser.yml#L4-L46
    ProxyCore {
        id: "glider",
        family: "glider",
        display_name: "glider",
        executable_names: &["glider.exe"],
        projects: &["glider", "nadoo"],
        automatic: true,
        recognition_note: None,
    },
    // WireGuard for Windows runs its tunnel service from the dedicated WireGuard image.
    // https://github.com/WireGuard/wireguard-windows/blob/6ece77bc487c8aa697e3c092197621c4f3e5ccb8/build.bat#L51-L56
    // https://github.com/WireGuard/wireguard-windows/blob/6ece77bc487c8aa697e3c092197621c4f3e5ccb8/docs/enterprise.md#L9-L22
    ProxyCore {
        id: "wireguard",
        family: "WireGuard",
        display_name: "WireGuard",
        executable_names: &["wireguard.exe"],
        projects: &["WireGuard", "WireGuard for Windows"],
        automatic: true,
        recognition_note: None,
    },
    // OpenVPN's Windows service starts this executable for the tunnel.
    // https://github.com/OpenVPN/openvpn/blob/v2.7.0/src/openvpnserv/common.c#L104-L105
    ProxyCore {
        id: "openvpn",
        family: "OpenVPN",
        display_name: "OpenVPN",
        executable_names: &["openvpn.exe"],
        projects: &["OpenVPN"],
        automatic: true,
        recognition_note: None,
    },
    // The Windows tailscaled process hosts the userspace tunnel engine.
    // https://github.com/tailscale/tailscale/blob/bb2f63bf649354ae6e65277d97525620c5a82e3b/cmd/tailscaled/tailscaled.go#L857-L870
    ProxyCore {
        id: "tailscale",
        family: "Tailscale",
        display_name: "Tailscale",
        executable_names: &["tailscaled.exe"],
        projects: &["Tailscale"],
        automatic: true,
        recognition_note: None,
    },
    // The installer uses these service images, and OneService owns the UDP transport.
    // https://github.com/zerotier/ZeroTierOne/blob/899352e38405968516bb12a770f0ac02f6058fa8/ext/installfiles/windows/ZeroTier%20One.aip#L95-L100
    // https://github.com/zerotier/ZeroTierOne/blob/899352e38405968516bb12a770f0ac02f6058fa8/service/OneService.cpp#L4467-L4479
    ProxyCore {
        id: "zerotier",
        family: "ZeroTier",
        display_name: "ZeroTier One",
        executable_names: &["zerotier-one_x64.exe", "zerotier-one_x86.exe"],
        projects: &["ZeroTier", "ZeroTier One"],
        automatic: true,
        recognition_note: None,
    },
    // Cloudflare's official Windows documentation names the tunnel service image.
    // https://github.com/cloudflare/cloudflare-docs/blob/53218cf32c3e2e702fea22afd8e7cf1367eb9953/src/content/docs/warp-client/get-started/windows.mdx#L32-L42
    ProxyCore {
        id: "cloudflare-warp",
        family: "Cloudflare WARP",
        display_name: "Cloudflare WARP",
        executable_names: &["warp-svc.exe"],
        projects: &["Cloudflare WARP", "Cloudflare One Client"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/windtf/wireproxy/releases/tag/v1.1.3
    ProxyCore {
        id: "wireproxy",
        family: "WireGuard",
        display_name: "wireproxy",
        executable_names: &["wireproxy.exe"],
        projects: &["wireproxy", "WireGuard"],
        automatic: true,
        recognition_note: None,
    },
    // Exact Windows archive members of the two tun2socks implementations.
    // https://github.com/xjasonlyu/tun2socks/releases/tag/v2.6.0
    // https://github.com/eycorsican/go-tun2socks/releases/tag/v1.16.11
    ProxyCore {
        id: "tun2socks",
        family: "tun2socks",
        display_name: "tun2socks",
        executable_names: &[
            "tun2socks-windows-386.exe",
            "tun2socks-windows-amd64.exe",
            "tun2socks-windows-amd64-v3.exe",
            "tun2socks-windows-arm32v7.exe",
            "tun2socks-windows-arm64.exe",
            "tun2socks-windows-4.0-386.exe",
            "tun2socks-windows-4.0-amd64.exe",
        ],
        projects: &["tun2socks", "go-tun2socks", "xjasonlyu", "eycorsican"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/tun2proxy/tun2proxy/releases/tag/v0.8.7
    ProxyCore {
        id: "tun2proxy",
        family: "Tun2proxy",
        display_name: "Tun2proxy",
        executable_names: &["tun2proxy-bin.exe"],
        projects: &["Tun2proxy"],
        automatic: true,
        recognition_note: None,
    },
    // https://github.com/heiher/hev-socks5-tunnel/releases/tag/2.21.0
    ProxyCore {
        id: "hev-socks5-tunnel",
        family: "tun2socks",
        display_name: "HevSocks5Tunnel",
        executable_names: &["hev-socks5-tunnel.exe"],
        projects: &["HevSocks5Tunnel", "tun2socks"],
        automatic: true,
        recognition_note: None,
    },
    // The upstream Windows example invokes this exact build target.
    // https://github.com/ambrop72/badvpn/wiki/Tun2socks
    ProxyCore {
        id: "badvpn-tun2socks",
        family: "tun2socks",
        display_name: "BadVPN tun2socks",
        executable_names: &["badvpn-tun2socks.exe"],
        projects: &["BadVPN", "tun2socks"],
        automatic: true,
        recognition_note: None,
    },
    // UU's default and Scoop installation layouts distinguish it from a same-name CLI.
    // https://github.com/xyu985694-web/UUAutoBoost/blob/102024d375f7a28006b8774cb13387c51fff8747/src/NativeMethods.cs#L203-L252
    // https://github.com/chawyehsu/dorado/blob/master/bucket/neteaseuu.json
    // https://github.com/chawyehsu/dorado/issues/875
    // https://github.com/CambrianTech/continuum/pull/4625
    ProxyCore {
        id: "netease-uu",
        family: "网易 UU 加速器",
        display_name: "网易 UU 加速器",
        executable_names: &[UU_EXECUTABLE, "uu_launcher.exe"],
        projects: &["UU 加速器", "网易 UU", "NetEase UU", "NeteaseGacc"],
        automatic: true,
        recognition_note: Some("uu.exe 结合安装路径识别"),
    },
    // The package manifest checks for the client's executable in the vendor payload.
    // https://www.leigod.com/download-win.html
    // https://github.com/CYoJkoY/extras-/blob/7693b7083e8b75d7b95f5b71c5d1cda95269ad83/bucket/LeiGod-Acc.json#L8-L16
    ProxyCore {
        id: "leigod",
        family: "雷神加速器",
        display_name: "雷神加速器",
        executable_names: &["leigod.exe"],
        projects: &["雷神加速器", "LeiGod"],
        automatic: true,
        recognition_note: None,
    },
    // https://www.xunyou.com/
    // https://github.com/LBEILC/Pane/issues/28
    ProxyCore {
        id: "xunyou",
        family: "迅游加速器",
        display_name: "迅游网游加速器",
        executable_names: &["xunyou.exe"],
        projects: &["迅游加速器", "XunYou"],
        automatic: true,
        recognition_note: None,
    },
    // The running image name is verified for the older Windows client.
    // https://www.htjsq.com/
    // https://github.com/L-HeliantHuS/DolphinQ_Script/blob/d7df8db3e0b57ee6a446ead3917330acc0d8b35f/STOP.py#L4-L24
    ProxyCore {
        id: "dolphinq",
        family: "海豚加速器",
        display_name: "海豚加速器",
        executable_names: &["DolphinQ.exe"],
        projects: &["海豚加速器", "DolphinQ"],
        automatic: true,
        recognition_note: None,
    },
    // The running image name is verified for the older Windows client.
    // https://storeedgefd.dsx.mp.microsoft.com/v9.0/products/xpdmx99s74q9q2?market=CN&locale=zh-CN&deviceFamily=Windows.Desktop
    // https://github.com/electron/electron/issues/36324
    ProxyCore {
        id: "biubiu",
        family: "biubiu 加速器",
        display_name: "biubiu 加速器",
        executable_names: &["biubiu.exe"],
        projects: &["biubiu", "biubiu 加速器"],
        automatic: true,
        recognition_note: None,
    },
    // The vendor identifies the forwarding core separately from its launcher.
    // https://docs.mudfish.net/v3/en/docs/mudfish-product/mudfish-cloud-vpn/mudfish-launcher/advanced/cli/
    ProxyCore {
        id: "mudfish",
        family: "Mudfish",
        display_name: "Mudfish Cloud VPN",
        executable_names: &["mudfish.exe"],
        projects: &["Mudfish", "Mudfish Cloud VPN"],
        automatic: true,
        recognition_note: None,
    },
    // The vendor confirms a Windows release. Community executable candidates remain unverified.
    // https://www.qiyou.cn/
    ProxyCore {
        id: "qiyou",
        family: "奇游加速器",
        display_name: "奇游加速器",
        executable_names: &[],
        projects: &["奇游加速器", "QiYou"],
        automatic: false,
        recognition_note: Some("可在运行后为已观察到的进程添加自定义规则。"),
    },
];

/// Match a Windows executable basename, with ASCII case ignored.
/// The ambiguous `uu.exe` name also requires a known absolute installation layout.
/// Filenames are classification hints and must not establish process trust.
pub fn match_proxy_core(executable_or_path: &str) -> Option<&'static ProxyCore> {
    let basename = executable_or_path.rsplit(['\\', '/']).next()?;
    if basename.eq_ignore_ascii_case(UU_EXECUTABLE) && !is_uu_install_path(executable_or_path) {
        return None;
    }
    BUILTIN_PROXY_CORES.iter().find(|core| {
        core.automatic
            && core
                .executable_names
                .iter()
                .any(|name| name.eq_ignore_ascii_case(basename))
    })
}

fn is_uu_install_path(path: &str) -> bool {
    let absolute = matches!(
        path.as_bytes(),
        [b'A'..=b'Z' | b'a'..=b'z', b':', b'\\' | b'/', ..] | [b'\\' | b'/', b'\\' | b'/', ..]
    );
    if !absolute {
        return false;
    }
    let mut parents = path.rsplit(['\\', '/']).skip(1);
    let (Some(directory), Some(parent)) = (parents.next(), parents.next()) else {
        return false;
    };
    if directory.eq_ignore_ascii_case("UU") && parent.eq_ignore_ascii_case("Netease") {
        return true;
    }
    let Some(grandparent) = parents.next() else {
        return false;
    };
    let version = directory.contains('.')
        && directory
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()));
    (parent.eq_ignore_ascii_case("UU") && grandparent.eq_ignore_ascii_case("Netease") && version)
        || (parent.eq_ignore_ascii_case("neteaseuu")
            && grandparent.eq_ignore_ascii_case("apps")
            && (version || directory.eq_ignore_ascii_case("current")))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn every_catalog_name_has_one_exact_owner() {
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        for core in BUILTIN_PROXY_CORES {
            assert!(ids.insert(core.id));
            assert!(!core.automatic || !core.executable_names.is_empty());
            for name in core.executable_names {
                assert!(name.ends_with(".exe"));
                assert!(!name.contains(['\\', '/']));
                assert!(names.insert(name.to_ascii_lowercase()), "duplicate {name}");
                let expected = (core.automatic && *name != UU_EXECUTABLE).then_some(core);
                assert_eq!(match_proxy_core(name), expected);
                let path = format!("C:/Proxy Tools/{}", name.to_ascii_uppercase());
                assert_eq!(match_proxy_core(&path), expected);
            }
        }
    }

    #[test]
    fn match_proxy_core_requires_the_complete_basename() {
        assert_eq!(
            match_proxy_core(r"C:\Proxy Tools\MIHOMO.EXE").unwrap().id,
            "mihomo"
        );
        for name in [
            "",
            "mihomo",
            "mihomo.exe.tmp",
            "mihomo.exe ",
            "my-mihomo.exe",
            "mihomo-helper.exe",
            "mihomo-updater.exe",
            "mihomo-windows-amd64-v1.19.34.exe",
            "mihomo-windows-amd64-helper.exe",
            "clash-verge.exe",
            "GUI.for.Clash.exe",
            "FlClash.exe",
            "FlClashHelperService.exe",
            "clashmi.exe",
            "clash.meta.exe",
            "clash-win32.exe",
            "clash-win-arm64.exe",
            "meow-cli.exe",
            "sparkle-service.exe",
            "System",
            "system.exe",
            "svchost.exe",
            "wg.exe",
            "openvpn-gui.exe",
            "openvpnserv.exe",
            "tailscale-ipn.exe",
            "zerotier_desktop_ui.exe",
            "Cloudflare WARP.exe",
            "warp-updater.exe",
            "leishensdk.exe",
            "xroute.exe",
            "XunYouUpdate.exe",
            "qiyou.exe",
            "Hiddify.exe",
            "HiddifyAdmin.exe",
            "HiddifyCore.exe",
            "HiddifyCli.exe",
            "v2ctl.exe",
            "wxray.exe",
            "ssmanager.exe",
            "nekobox.exe",
            "Throne.exe",
            "python.exe",
            r"C:\mihomo.exe\browser.exe",
            r"C:\Tools\mihomo.exe\",
        ] {
            assert!(match_proxy_core(name).is_none(), "unexpected {name}");
        }
    }

    #[test]
    fn uu_common_basename_requires_a_verified_installation_layout() {
        for path in [
            r"C:\Program Files (x86)\Netease\UU\uu.exe",
            r"C:\Program Files\Netease\UU\6.25.4.5262\UU.EXE",
            r"D:/Tools/NETEASE/uu/UU.exe",
            r"C:\Users\fixture\scoop\apps\neteaseuu\current\uu.exe",
            r"D:\Portable\SCOOP\APPS\NETEASEUU\6.25.4.5262\UU.EXE",
            r"\\?\C:\Program Files\Netease\UU\uu.exe",
            "uu_launcher.exe",
        ] {
            assert_eq!(
                match_proxy_core(path).map(|core| core.id),
                Some("netease-uu"),
                "unrecognized {path}"
            );
        }
        for path in [
            "uu.exe",
            r"Netease\UU\uu.exe",
            r"C:\Program Files\Continuum\uu.exe",
            r"C:\Tools\NeteaseOther\UU\uu.exe",
            r"C:\Tools\Netease\UUupdate\uu.exe",
            r"C:\Tools\Netease\UU\other\uu.exe",
            r"C:\Tools\Netease\UU\6.25..5262\uu.exe",
            r"C:\Tools\other\neteaseuu\current\uu.exe",
            r"C:\Tools\apps\neteaseuu-other\current\uu.exe",
            r"C:\Tools\apps\neteaseuu\current\uu.exe.tmp",
        ] {
            assert!(match_proxy_core(path).is_none(), "unexpected {path}");
        }
    }
}
