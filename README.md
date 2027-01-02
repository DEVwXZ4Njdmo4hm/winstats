# winstats by Capri XXI

> Version: 0.3.17+R2

This is my personal fork of [mgvs/winstats](https://github.com/mgvs/winstats), based on [v0.3.17](https://github.com/mgvs/winstats/tree/v0.3.17).
It also incorporates the Windows desktop changes from upstream PRs [#24](https://github.com/mgvs/winstats/pull/24), [#25](https://github.com/mgvs/winstats/pull/25), [#26](https://github.com/mgvs/winstats/pull/26), and [#27](https://github.com/mgvs/winstats/pull/27), plus the card-style popups from [#28](https://github.com/mgvs/winstats/pull/28).

Thanks to Oleksandr Zhabotynskyi for creating the original winstats. This fork is licensed under the [MIT License](LICENSE).

## What I Modified

- Removed the remote monitoring agent, remote connections, and update checks.
- Limited language support to **English** (default) and **Simplified Chinese**.
- Switched the interface fonts to RobotoMono Nerd Font and HarmonyOS Sans SC.
- Added **↑** and **↓** for upload and download speeds, with upload first by default. **R** and **W** mark disk reads and writes.
- Gave the right-click menu and its **Settings** submenu a WinUI 3 look with custom icons.
- Added a process list to the **Network** card (**requires administrator privileges**). Set **Background sampling** (off by default) to **ON** to track per-process traffic while the card is closed, but doing so will incur some additional performance overhead.
- Changed **Top processes** on every card to rank and display usage averaged over the last three samples.

## Requirements

This fork is built for Windows 10 and 11 (x64 only).

Before running this modified version, install all four `.ttf` files in Windows, either from [`3rd/`](3rd/) or from another location of your choice. The fonts are not embedded in `winstats.exe`.

- [**RobotoMono Nerd Font**](https://www.nerdfonts.com/font-downloads) (Regular and SemiBold) provides text, numbers, and the disconnected adapter icon (`U+F098E`).
- [**HarmonyOS Sans SC**](https://developer.huawei.com/consumer/cn/design/resource-V1/) (Regular and Bold) is used for Han characters, Bopomofo, CJK punctuation, full-width characters, and symbols.

## Build from source

Install [Git for Windows](https://git-scm.com/downloads/win), [Rust via rustup](https://rustup.rs/), and [Visual Studio Build Tools](https://visualstudio.microsoft.com/downloads/). In the Visual Studio Installer, select **Desktop development with C++** to get the x64 MSVC tools and the Windows SDK.

Run these commands in Developer PowerShell for Visual Studio.

```powershell
git clone https://github.com/DEVwXZ4Njdmo4hm/winstats.git
Set-Location winstats
cargo build --release --locked
```

The release executable is `target\release\winstats.exe`. You can copy it to a folder of your choice and run it from there.
