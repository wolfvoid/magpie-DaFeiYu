# 原生 Wayland 外壳

GTK3 + gtk-layer-shell + WebKitGTK 4.1 的宿主程序，把桌宠做成 Wayland layer surface，并复用 Electron 版同一份 `src/` UI。

- 完整说明、依赖、已验证项与已知限制：[`docs/linux-native.md`](../docs/linux-native.md)
- 构建：`cargo build --release --manifest-path linux/Cargo.toml`
- 运行：`DAFEIYU_ROOT="$PWD" ./linux/target/release/BlueDaFeiYu`（在仓库根目录）
- 安装到用户目录（菜单项 + 可选自启）：`./linux/install.sh [--autostart|--uninstall]`
- 测试：`cargo test --manifest-path linux/Cargo.toml`

首次运行前需要素材：`python3 scripts/download_assets.py`。
