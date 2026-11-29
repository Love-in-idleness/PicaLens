# Linux Mint 27（Cinnamon 6.8 Wayland）交互扩展

> **当前状态**：已完成 Cinnamon 6.8 Wayland 交互扩展、全局快捷键集成（`org.cinnamon.desktop.keybindings`）及 `.deb` 打包接入，待在 Linux Mint 27 "Adrien"（Ubuntu 26.04 LTS / Cinnamon 6.8 Wayland）实机或虚拟机中完成最终输入验收。

---

## 1. 架构与支持范围

- **会话要求**：Linux Mint 27 Beta 默认登录会话仍为 X11；请在登录界面切换至 **Cinnamon（Wayland）** 会话后使用 PicaLens。
- **交互全屏**：由随 `.deb` 安装的 Cinnamon 扩展（[cinnamon/picalens@love-in-idleness.github.io/extension.js](../cinnamon/picalens@love-in-idleness.github.io/extension.js)）通过 D-Bus（`org.Cinnamon` · `io.github.LoveInIdleness.PicaLens.Cinnamon1`）直接变换窗口演员，支持：
  - 等比适应 / 裁剪铺满 / 拉伸铺满
  - 自定义逻辑像素裁剪、静止自动隐藏光标、放大期间防息屏
  - 按应用自动选择预设（`GetActiveAppId`）与快捷键直放大当前活动窗口
  - 自动隐藏并恢复当前显示器的所有 Cinnamon 面板，屏蔽黑边点击
- **全局快捷键**：在 PicaLens **「设置 → 快捷键」** 中可直接可视化修改并检测冲突（持久化至 `org.cinnamon.desktop.keybindings` 自定义快捷键）。
- **只读预览（含全部 GPU 超分）**：窗口化、整数倍、最近邻以及 FSR 1 / SGSR / CAS / Sharp-Bilinear / xBRZ / CRT / Anime4K 等超分滤镜，可通过 Cinnamon 6.8 的 ScreenCast Portal（`xdg-desktop-portal-xapp` + PipeWire）显式使用只读预览。

---

## 2. 安装与启用扩展

### 通过安装包安装

`.deb` 包会自动将扩展安装到 `/usr/share/cinnamon/extensions/picalens@love-in-idleness.github.io/`：

1. 安装 `.deb` 包后注销并重新登录 **Cinnamon（Wayland）** 会话。
2. 在 **系统设置 → 扩展** 中启用 **PicaLens**；或执行命令启用：
   ```sh
   current=$(gsettings get org.cinnamon enabled-extensions)
   # 如列表中尚未包含 picalens@love-in-idleness.github.io，则追加启用
   python3 -c '
   import ast, subprocess
   uuid = "picalens@love-in-idleness.github.io"
   raw = subprocess.check_output(["gsettings", "get", "org.cinnamon", "enabled-extensions"], text=True).strip()
   items = ast.literal_eval(raw) if raw != "@as []" else []
   if uuid not in items:
       items.append(uuid)
       subprocess.check_call(["gsettings", "set", "org.cinnamon", "enabled-extensions", str(items)])
   '
   ```

### 本地源码测试安装

```sh
mkdir -p ~/.local/share/cinnamon/extensions
cp -r cinnamon/picalens@love-in-idleness.github.io ~/.local/share/cinnamon/extensions/
```

---

## 3. XWayland 说明与实测开关

出于零误投原则，Cinnamon 扩展默认仅在交互选窗与快捷键直放大中列出 **原生 Wayland 窗口**（或检测到 Muffin 支持 `actor.transform_xwayland_input` 时自动支持 XWayland）。

若需在 Linux Mint 27 实机中测试原版 Muffin 对 XWayland 窗口的缩放命中表现，可在启动 Cinnamon 会话前设置环境变量临时放开：

```sh
PICALENS_CINNAMON_ALLOW_XWAYLAND=1
```

在未确认 XWayland 九点点击命中无偏移前，XWayland 窗口请优先使用「只读全屏预览」预设或 Gamescope 启动页。

---

## 4. 验收清单

在 Linux Mint 27（Cinnamon 6.8 Wayland）100% 与 150% 缩放下分别验证：

1. **Portal 探针**：运行 `picalens-probe --desktop-only` 与 `picalens-probe`，确认单窗流捕获与遮挡出帧。
2. **快捷键**：在 PicaLens「设置」页绑定快捷键，确认写入 `org.cinnamon.desktop.keybindings` 且按快捷键可直接放大/恢复当前活动窗口。
3. **原生 Wayland 交互**：使用 `picalens-test-window` 与 `--sentinel`，核对 1–9 九点点击、滚轮、A 键、黑边零误投、裁剪后坐标对齐、静止隐藏光标及面板隐藏/恢复。
4. **异常清理**：验证 `Esc`、切焦点、打开 Expo/概览、锁屏、关闭源窗与强杀 PicaLens 后窗口和面板均完整恢复。
