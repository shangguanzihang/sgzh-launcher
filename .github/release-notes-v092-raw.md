VODKA **0.9.2 · raw PS5 haptics（PR544 手感）** 的 GitHub Actions 云编译成品，非官方构建。

**来源**
- 代码：官方 VODKA v0.9.2（tag v0.9.2，取自官方镜像 `git.gtahub.st/github/git.vodka.build--skuza--vodka`）
- 改动：只改了 `crates/larp-hle/src/modules/gameinput/haptics.rs` 的 `Band::push`——把 0.9.2 自带的 `Felt`（200 Hz 分频 + 55–110 Hz 低频重合成）和 `Limit`/`fuller`（限幅 + 波形整形）旁路掉，改回 PR544（dualsense-ps5-parity）的原始路径：输入钳到 ±1 → 1.3 kHz 低通 → 加电机信号 → 钳到 ±1 直接发给作动器
- 其余 0.9.2 的全部内容原样保留（帧节奏、mod profiles、按键重映射、越南语、DualSense 扳机/扬声器/灯条等）
- 由于云端 runner 的 DXC 版本不同，构建脚本自动把 `SHADER_PACK_SHA256` 更新为实际编译结果的哈希并重编启动器

**和官方 0.9.2 的区别**
- 震动不再做 200 Hz 以上稳态声音的低频重合成、不再限幅到 0.98；强信号会像 PS5 那样钳到满幅——手感更“猛/锐”，即 PR544 那个版本的手感
- `Vibration strength` / `Haptics boost` 的设置仍然存在，默认（10 / off）= PR544 式原强度；boost 可再放大

**安装**
1. 下载 `vodka-win64.zip` 并解压
2. 备份原有的 `vodka.exe`、`vodka-launcher.exe`、`shader-replace\`
3. 把 `vodka.exe`、`vodka-launcher.exe`、`shader-replace\` 覆盖进你的 VODKA 目录
4. 保留 `data` / `cache` / `dlss` / `streamline` / `mfg` / `mods` / 配置文件，不要删

**校验**
- `vodka-win64.zip` SHA-256：`__ZIPHASH__`
- `SHA256SUMS.txt` 内容：
```
__SUMS__
```

**许可**：GPL-3.0（沿用上游 VODKA 许可）。本构建仅供个人使用，不包含任何游戏文件。
