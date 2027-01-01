# winstats

This is my personal fork of [mgvs/winstats](https://github.com/mgvs/winstats), based on [v0.3.17](https://github.com/mgvs/winstats/tree/v0.3.17).
It also incorporates the Windows desktop changes from upstream PRs [#24](https://github.com/mgvs/winstats/pull/24), [#25](https://github.com/mgvs/winstats/pull/25), [#26](https://github.com/mgvs/winstats/pull/26), and [#27](https://github.com/mgvs/winstats/pull/27).

This version runs only on Windows 10/11 x64. I removed remote monitoring and update checks, changed the taskbar fonts, and added labels for network and disk activity. ↑ and ↓ show upload and download speeds, while R and W show disk read and write speeds.

The interface supports only **English** (default) and **Simplified Chinese**. Right-click a widget and select **Language** to switch between them.

Originally written by Oleksandr Zhabotynskyi. Modified by Capri XXI. Licensed under the [MIT License](LICENSE).

## Requirements

Install both font families in Windows before running this fork. The executable does not include them.

- **RobotoMono Nerd Font** (Regular and SemiBold) is the default for text and numbers.
- **HarmonyOS Sans SC** (Regular and Bold) is used for Han characters, Bopomofo, CJK punctuation, full-width characters, and symbols.
