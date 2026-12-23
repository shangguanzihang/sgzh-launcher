VODKA **0.9.1 + DualSense PS5 Parity（PR #544）** 的 GitHub Actions 云编译成品，非官方构建。

**来源**
- 上游代码：VODKA 官方 v0.9.1（官方 GitHub 仓库遭 DMCA 下架后，代码取自官方自建 Git `git.vodka.build`）
- 合并的 PR：DualSense PS5 Parity（蓝牙触觉、自适应扳机、手柄扬声器、灯条、警用电台等）
- 合并冲突已全部解决（sdl.rs / tests_contract.rs / sections.ts / render.ts / README.md），启动器 441 项测试全部通过
- 由于云端 runner 的 DXC 版本不同，构建脚本自动把 `SHADER_PACK_SHA256` 更新为实际编译结果的哈希并重编启动器

**包含内容**

### DualSense（来自 PR #544）
- 修复 DualSense 触觉通道（HD haptics），触觉增益 +20 dB（PS5 水平）
- 自适应扳机增强、自适应限速器、R2 70% notch
- 手柄扬声器（电话 / 警用电台）、灯条（警车红蓝闪）、触摸板地图、PS5 按键图标等
- 蓝牙连接需配合 DS5 Untethered 或 DualFusion 虚拟 DS5（虚拟成有线）使用

### 官方 v0.9.1（相对 0.9.0 的变化，节选）
- Raw reflections（新功能，默认关）：更清晰完整的反射，尤其夜间水面；与 DLSS Ray Reconstruction 搭配使用
- 驾驶中纹理流式加载显著加快：城区晚到纹理细节约减 30%，180 km/h 下 FPS +6.2%
- 修复车灯下路面的同心圆环摩尔纹；修复局部阴影 8x8 暗块与闪烁
- 存档发现与备份安全：可找到其他安装目录的进度，旧托管备份不再自动清除
- 音频掉线可选设置；性能覆盖层记忆 Off/Simple/Full 档位；设置菜单可移到 F1–F4
- 修复两处剧情任务脚本崩溃（含飓风任务相关）
- ⚠️ AMD Radeon 支持仍为实验性（RDNA 2+）

**安装**
1. 下载 `vodka-win64.zip` 并解压
2. 备份原有的 `vodka.exe`、`vodka-launcher.exe`、`shader-replace\`
3. 把 `vodka.exe`、`vodka-launcher.exe`、`shader-replace\` 覆盖进你的 VODKA 目录
4. 保留 `data` / `cache` / `dlss` / `streamline` / `mfg` / `mods` / 配置文件，不要删
5. 首次启动会做一次着色器更新，之后缓存保持热态
6. 手柄 USB 直连；无线用 DS5 Untethered / DualFusion 虚拟成有线

**校验**
- `vodka-win64.zip` SHA-256: `__ZIPHASH__`
- 完整文件哈希清单（见附件 `SHA256SUMS.txt`）：

```
__SUMS__
```

**说明**
- 仅为社区 PR 的编译成品，供测试体验
- 遵循原项目开源协议（GPL-3.0）；源码见上游仓库与 PR #544
