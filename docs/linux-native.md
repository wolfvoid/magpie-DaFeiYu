# 原生 Wayland 桌宠外壳（linux/）

`linux/` 里是一个 **GTK3 + gtk-layer-shell + WebKitGTK 4.1** 的宿主程序，用和 Electron 版**同一份** `src/pet.html`、`src/pet.css`、`src/pet.mjs`、`src/panel.html`、`src/panel.js` 渲染桌宠与陪伴面板。

Electron 在原生 Wayland 下不能被定位，`setIgnoreMouseEvents` 在 Linux 上只有 X11 分支（`shell/browser/native_window_views.cc` 里 `if (x11_util::IsX11())`），所以原生 Wayland 对 Electron 是死路。这个外壳换掉的是**窗口层**，UI 代码不动：

| Electron 版 | 原生外壳 |
| --- | --- |
| `BrowserWindow`（xdg_toplevel，会进窗口列表/被平铺） | `zwlr_layer_surface_v1` 覆盖层，不是窗口 |
| `setPosition()` 与主进程轮询光标算拖拽 | layer-shell 边距（锚定左上角，改 margin 即移动） |
| `setIgnoreMouseEvents(true, { forward: true })` | `wl_surface.set_input_region()`，按实际绘制内容计算矩形 |
| `preload.cjs` + IPC | 注入的 `preload.js`：`window.webkit.messageHandlers.pet` ⇄ `window.pet` |
| 主进程读 `127.0.0.1:3425` | `src/magpie.rs`（`src/magpie.mjs` 的 Rust 移植） |
| 原生 `Menu` 弹出菜单 | 页面内 DOM 菜单（layer surface 不能弹 GTK 菜单） |
| Electron 托盘 | `libappindicator3` 的 StatusNotifierItem，菜单项与页面菜单共用同一套 action id |

## 依赖

- GTK 3.24+、`gtk-layer-shell`（GTK3 版）、WebKitGTK 4.1（`webkit2gtk-4.1` > 2.40）、GStreamer 及 VP8/VP9 alpha 解码插件
- `libappindicator3`（可选，只用于托盘图标；缺了也能跑，退出改走页面菜单）
- Rust 1.75+
- 合成器需支持 `wlr-layer-shell`（Hyprland、sway、KDE 等）

Arch 上的安装：

```sh
sudo pacman -S --needed gtk3 gtk-layer-shell webkit2gtk-4.1 gst-plugins-good gst-plugins-bad libappindicator-gtk3 rust
```

> 没有用 GTK4 + WebKitGTK 6.0：WebKitGTK 6.0 目前不在 Arch 主仓库，且 GTK3 版 `gtk-layer-shell` 与 `webkit2gtk-4.1` 已经在系统里，`linux/` 不需要改动系统依赖即可构建。

## 构建与运行

动画素材要先下载（`npm run build` 之前的那步，和 Electron 版相同）：

```sh
python3 scripts/download_assets.py    # 106 段 webm，约 52 MB，逐文件校验
cargo build --release --manifest-path linux/Cargo.toml

# 从仓库根目录运行（外壳需要 src/ 与 assets/）
DAFEIYU_ROOT="$PWD" ./linux/target/release/BlueDaFeiYu
```

`DAFEIYU_ROOT` 只是方便从源码运行；缺省时会从可执行文件向上找 `src/pet.html`，所以把 `BlueDaFeiYu`、`src/`、`assets/` 放一起也能直接跑。

装进用户目录（菜单项 + 可选自启，不需要 root）：

```sh
./linux/install.sh                 # 装到 ~/.local/share/magpie-DaFeiYu
./linux/install.sh --autostart     # 同时设置开机自启
./linux/install.sh --uninstall     # 移除程序，保留设置
```

环境变量：

| 变量 | 作用 |
| --- | --- |
| `DAFEIYU_ROOT` | 指定 `src/`、`assets/` 所在目录 |
| `DAFEIYU_DEBUG=1` | 把 `window.pet` 消息打到 stderr |
| `DAFEIYU_SELFTEST=1` | 脚本化冒烟：播动作、开菜单、改大小、开面板、暂停 |
| `DAFEIYU_NO_INPUT_REGION=1` | 不设置输入区域（整个 surface 都接收点击，仅排查用） |
| `MAGPIE_API_KEY` | 覆盖本机网关 token（与 Electron 版同一规则） |

设置沿用 Electron 版的路径：`$XDG_CONFIG_HOME/BlueDaFeiYu-Codex/settings.json`（缺省 `~/.config/BlueDaFeiYu-Codex/settings.json`），两个外壳共用同一份设置。

## 已验证 / 未验证

在这台机器（Arch + Hyprland + 2560×1600/1920×1080，x86_64）上实测通过：

- 透明覆盖层：`hyprctl layers` 里是 `dafeiyu-pet` 的 layer surface，**不是**窗口，不进 alt-tab
- 动画：106 段 webm 的 **VP9 alpha** 由 GStreamer 解出真透明，和 Electron 版一致
- 数据：请求灯泡、账号额度徽章、陪伴面板都读到本机 Magpie 真实数据（订阅百分比 + API 余额）
- 尺寸自适应：`api.resize()` 让窗口从 460×371 长到 460×505，切到大号后 560×561
- 动作点播、暂停、设置写盘（`settings.json` 里 `size`/`x`/`y` 落盘）
- DOM 菜单：分组、勾选状态、滚动
- 陪伴面板：layer-shell 居中面板，显示真实额度与重置时间
- 点击穿透实现：`WAYLAND_DEBUG=1` 抓到 `wl_compositor.create_region` / `wl_region.add(x,y,w,h)` / `wl_surface.set_input_region()`，坐标来自页面实测矩形

- 指针：点击（换动作、底栏按钮、菜单项）与按住拖动鱼身都可用
- 甩动：`DAFEIYU_SELFTEST=1` 里注入一次 `(-1200,-600)` 的释放速度，桌宠滑出 963 px、撞顶边后反弹下落并停住（`selftest: throw from …` → 位置从 1488,38 到 525,333）
- 托盘：`org.kde.StatusNotifierWatcher` 里注册出 `blue_dafeiyu` 一项，`Title`/`Menu`/`Status` 正常，waybar 的 tray 模块直接显示

**没法用真实鼠标自动验证的部分**：甩动的手感（这台机器没有 `/dev/uinput`，`xdotool` 的 XTEST 合成事件不会转发给原生 Wayland 客户端，`hyprctl dispatch movecursor` 只移动光标不产生按钮事件）。路径本身已用注入速度验证过，参数与 Electron 版一致（16ms 步进、`vx*-0.65`/`vy*-0.55` 反弹、4.5 秒或低速停止）。

### 拖拽为什么拆成三段

在 layer surface 上，输入事件的三个部分到达情况完全不同（都在 Hyprland 上实测过）：

| 事件 | 结果 |
| --- | --- |
| 页面收到 `pointerdown` / `pointerup` | 到，但只够触发 `pet.mjs` 的点击与拖拽反馈动画 |
| 页面收到连续的 `pointermove` | 不到（只有跨过 5px 阈值的那一两次） |
| WebView 的 `button-press-event` 信号 | 不到：WebKit 用自己的 gesture controller 在 capture 阶段认领了按钮序列 |
| WebView 的 `motion-notify-event` 信号 | 到 |

所以几何由三处协作：页面的 `drag-start`/`drag-end` 负责起止（`window.pet.drag`），GTK 的移动事件负责位移，另加一个 capture 阶段的 `GestureMultiPress` 作为独立按下来源；`start_drag`/`finish_drag` 幂等，谁先到谁生效，窗口位置只有原生侧一个主人。

## 已知限制

- 陪伴面板没有窗口装饰，用 **Esc** 关闭（`panel-close` 消息）。
- 托盘菜单里的「点播全部动作」会打开页面内菜单（动作列表在页面上滚动，比 dbusmenu 子菜单更好用）。
- 托盘图标用的是 `assets/tray-icon.png`（`npm run build` 从 `magpie/icon.png` 生成），没有单独的 Wayland 尺寸变体。
- 只支持 layer-shell 合成器；不支持的合成器会直接退出并提示改用 Electron 版的 `--ozone-platform=x11`。
- Electron 版的 Magpie 插件页（`magpie/`）与本外壳无关。
- Windows/macOS 行为完全不变：`linux/` 不参与 Electron 打包，`scripts/package.mjs` 的目标平台没有变化。

## 代码地图

| 文件 | 职责 |
| --- | --- |
| `src/main.rs` | 组装层：窗口、layer-shell、后端轮询线程、消息分发、菜单、面板 |
| `src/layer.rs` | `gtk-layer-shell` 与 `wl_surface.set_input_region` 的 FFI（GTK3 没有对应绑定） |
| `src/bridge.rs` | WebKit 页面构造、注入脚本、双向 JSON |
| `src/preload.js` | `window.pet` 桥、`screenX/screenY` 补偿、拖拽增量、输入区域矩形、DOM 菜单 |
| `src/serve.rs` | 只读的 `127.0.0.1` HTTP 服务：把 `src/` + `assets/` 供页面加载（`file://` 会被页面 CSP 的 `'self'` 拒绝） |
| `src/magpie.rs` | `src/magpie.mjs` 的移植（活动、额度、缓存合并），含单元测试 |
| `src/settings.rs` | `settings.json` 读写与校验（与 `src/main.cjs` 一致） |
| `src/drag.rs` | 边缘夹取、速度估计、甩动动量（`src/position.cjs` + `moveTick` 的移植） |

## 测试

```sh
cargo test --manifest-path linux/Cargo.toml
```

覆盖：Magpie JSON 形状与状态机、端口/token 解析、额度归一化与缓存合并、设置读写与校验、边缘夹取与动量、输入区域的矩形/百分比解码/HTTP 范围请求。
