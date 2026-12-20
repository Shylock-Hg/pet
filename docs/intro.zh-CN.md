# 编译完了？让猫叫你！

[![在哔哩哔哩观看 40 秒的 pet 桌宠演示](pet-intro.webp)](https://www.bilibili.com/video/BV1rCUxzUEsM/)

pet 是用 Rust 写的 Linux 桌宠。跑测试时，你可以让桌角的 Mochi 在测试通过后响一声，弹出通知。
视频用的是内置的备用猫咪形象。首次构建会尝试下载[默认动画包](../README.md#animation-assets)，所以你看到的 Mochi 可能长得不一样。

## 启动桌宠

在 Linux 上准备好 Wayland 桌面、Rust 1.93 或更新版本和 ALSA 开发库（Debian 和 Ubuntu 上的 `libasound2-dev`）。
在项目根目录运行以下命令。如果桌宠已经在运行，可以直接试试下面的互动。

```sh
cargo run -p pet-desktop
```

在支持 `wlr-layer-shell` 的桌面上，Mochi 会置顶显示。按住左键拖动它，单击摸摸它，双击喂食。

## 哄它睡觉

在项目根目录打开另一个终端。先构建 `petctl`，把它加入当前终端的搜索路径，再让 Mochi 打个盹。单击就能叫醒它。

```sh
cargo build -p petctl
export PATH="${CARGO_TARGET_DIR:-$PWD/target}/debug:$PATH"
petctl interact sleep
```

## 测试通过时发通知

`&&` 让第二条命令只在测试成功时运行。听到提示音后，点击气泡就能关闭提醒。

```sh
cargo test && \
  petctl alert -T "Tests passed" \
  -b "All green!" -s success
```

## 提醒自己喝水

脚本也可以直接调用[本地 HTTP 接口](protocol.md)。下面的命令使用默认端口，立即发送一条普通提醒。

```sh
curl http://127.0.0.1:47831/alert \
  -d 'title=Water+break' \
  -d 'body=Take+a+sip!'
```
