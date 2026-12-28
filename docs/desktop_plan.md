# 桌面体系推进计划（每 zone 私有 framebuffer + 真实 Linux 桌面）

> 状态基线：`twm` 单 zone / 双 zone 会话已通过（`tests/run_x11_wm.sh`、`tests/run_x11_zones.sh`）；
> `openbox` 单 zone 会话已通过（`tests/run_x11_openbox.sh` → `X11_OB_PASS`），
> 双 zone 并发 openbox 会话已通过（`tests/run_x11_openbox_zones.sh` → `X11_OBZ_PASS`）。
> 本文档记录剩余待办与验收标准，作为后续工作的清单。

## 0. 总体目标

- 每个 zone 拥有私有 framebuffer SharedPages（`fb-zone-<letter>[.N]`），
  同时是 zone compositor 的 framebuffer、guest `/dev/fb0`（零拷贝）和
  virtio-gpu server virtio-gpu resource backing；host 只有一个 scanout，通过 `SET_SCANOUT`
  零拷贝切换。
- zone 内运行**真实的 Linux 桌面**：X11（Xorg + fbdev + 真实 evdev 输入驱动）
  和 Wayland（sway / labwc），键鼠由外部 `input-page` 注入，不使用 XTEST。
- 零内核改动，策略只在 ring-3。

## 1. 当前进行中：openbox（完整 X11 会话）

### 已完成
- [x] `tests/run_x11_openbox.sh`：自包含打包 openbox + 63 个依赖库 +
  `/usr/share/X11/locale` + `Clearlooks/Default` 主题 + fontconfig/DejaVu 字体 +
  精简 `rc.xml`；启动参数 `--sm-disable`；`X11_WM_ARGS` 支持。
- [x] 定位并修复 linuxserver 三处问题：
  1. VMA 拆分/裁剪未同步 `Backing::Rootfs` 的文件偏移（`clip_vma`）；
  2. `mmap(MAP_FIXED)` 未推进 `mmap_next`、未清理被覆盖的旧物化页、
     不支持 `MAP_FIXED_NOREPLACE`；
  3. `CLONE_THREAD` 线程持有独立的内存状态，线程内 `mmap`（glibc malloc arena）
     对 leader/fork 子进程不可见；修复为线程事件期间临时借用 leader 的
     `pages/huge/vmas/brk/mmap_next`（`swap_procs_asmem`），线程组 fatal
     fault/exit 一起终止。

### 已完成
- [x] `tests/run_x11_openbox.sh` → `X11_OB_PASS`：`WM_READY=1`、
  `WM_MANAGED=1 ORIGIN=1,14`、外部 evdev 键鼠事件送达、`FB0_PIXELS_OK`、
  `X11_DEMO_OK`，zone SharedPages 校验绿底+红块存在。
- [x] `x11demo.c`：WM 模式下等待 reparent 后查询 EWMH 属性（twm 不设置该属性
  也不会阻塞）；窗口背景色用 `bg`（WM resize 时新暴露区域颜色正确）；
  等待窗口 geometry 稳定后再绘制；处理 `Expose` 重绘；`/dev/fb0` 读回改为
  扫描整个 framebuffer 校验背景色与前景色（不依赖 WM 放置的窗口原点）。
- [x] `x11_launcher.c`：`X11_WM_ARGS` 支持；twm 默认附加 `-f /etc/X11/twmrc`；
  WM 存活/退出状态输出。
- [x] `tests/run_x11_zones.sh`：双 zone 像素校验改为扫描各自 framebuffer
  （WM 可任意放置窗口）。
- [x] 调试输出清理（linuxserver 仅保留精简 segv 摘要，`x11_launcher` 去掉
  WM 重定向与 `LD_DEBUG`）。
- [x] 回归通过：`run_x11_wm.sh`（`X11_WM_PASS`）、`run_x11_zones.sh`
  （`X11_ZONES_PASS`）、`run_x11_evdev.sh`（`X11_EVDEV_PASS`）、
  `run_x11_fb0.sh`（`X11_FB0_PASS`）。
- [x] 提交并推送 cube。

### 后续可优化
- [ ] 128x96 屏幕上 openbox 装饰/布局优化（无标题栏、1px 边框）或增大分辨率。
- [ ] `run_fb0_display.sh` 回归。
- [x] openbox 双 zone 并发会话测试：`tests/run_x11_openbox_zones.sh` →
  `X11_OBZ_PASS`（两 zone 各自 openbox：`WM_READY=1`、`WM_MANAGED=1
  ORIGIN=1,14`、输入隔离 KEY_A/KEY_B、`X11_DEMO_OK`、各自 framebuffer
  颜色校验 a=绿/红 b=蓝/白、displayd scanout 切换）。
- [x] linuxserver：外层事件循环的 `has_epoll` 判定跳过已退出任务，并在轮询
  循环中检查 `all exited` 后跳出（避免已退出任务残留的 pending 状态导致
  服务器空转、launcher 退出后测试无法结束）。
- [x] `x11_inject.rs` 轮数上限 300 → 2000（双 openbox 场景启动较慢，
  约 150s 内事件会提前停止）。

## 2. 桌面完善（使用真实桌面组件做 E2E 验证）

> 说明：面板、任务栏、焦点切换、拖拽、最大化/关闭等能力**由真实窗口管理器/
> 桌面组件（openbox、tint2、i3、xfce、sway/labwc）提供**，我们**不自己实现**
> 这些桌面功能。本节的工作是：把真实组件打包进自包含 rootfs，并用 E2E 测试
> 验证它们能在 zone 私有 framebuffer + 虚拟 evdev 环境中正常工作；如果它们
> 用到 linuxserver 尚未支持的 Linux ABI（syscall、/proc、/dev、/sys、dbus 等），
> 就补齐 linuxserver 的支持。

- [x] 面板/任务栏：打包真实 `tint2`（17.0.1：`tests/run_x11_panel.sh` 从 Ubuntu
  archive 获取并解包二进制 + 依赖库 + 128x96 `tint2rc`）进 rootfs 并随 Openbox
  启动，验证它在 128x96 zone 屏幕上渲染、点击其任务栏项可切换活动窗口
  （tint2 发 `_NET_ACTIVE_WINDOW`，Openbox 聚焦，客户端 `FOCUS w1/w2` 交替）
  → `X11_PANEL_PASS`。
  - 期间修复 linuxserver `FRAME_MAP` 4 KiB 窗口（16384 槽）被缓存映射耗尽后
    `fmap_va` 静默失败、导致大库页面未写入（tint2 的 librsvg 等）的问题：
    对 fmap 缓存做有界 FIFO 淘汰，窗口满时按需回收最旧映射。
- [ ] 根窗口背景：通过 WM 配置（如 openbox 的 rc.xml / i3 的壁纸设置）设置，
  不是自绘。
- [x] 多窗口 E2E 验证（验证的是真实 WM 提供的功能）：
  - [x] 启动两个 X 客户端窗口（`tests/x11multi.c`），均被 Openbox 管理；
  - [x] 焦点切换（点击标题栏聚焦、Alt+Tab 循环）——由 WM 实现，测试用外部
    evdev 注入按键/鼠标并检查焦点窗口变化（`FOCUS w1/w2`）；
  - [x] 窗口拖拽移动（拖标题栏，真实鼠标相对移动，`GEOM w1` 改变）；
  - [x] 窗口关闭（Alt+F4 → WM_DELETE_WINDOW），确认客户端窗口关闭；
  - [x] 窗口最大化/还原（Alt+F10，客户区 76x57 → 128x83 → 76x57）。
  - 脚本：`tests/run_x11_multi.sh` → `X11_MULTI_PASS`；注入器
    `tests/x11_multi_inject.rs`（脚本化事件序列）。
- [ ] 双 zone 各自运行 openbox 桌面（参照 `run_x11_zones.sh`），验证输入与
  framebuffer 隔离（已完成 `run_x11_openbox_zones.sh`）。

## 3. 其他窗口管理器 / 桌面环境

- [x] `i3`：自包含 rootfs（`tests/run_x11_i3.sh` 从 Ubuntu archive 获取 i3 4.25.1
  + libxcb-xkb/xinerama/cursor/xrm/render-util + libxkbcommon-x11 + libyajl +
  libev + 全部依赖库 + 精简 `/etc/i3/config`），验证 i3 平铺管理两个 X 客户端、
  Mod1+Left/Right 焦点切换、Mod1+f 全屏切换、Mod1+Shift+q 关闭窗口
  → `X11_I3_PASS`（连续 2 次通过）。
- [ ] `xfce`（xfwm4 + 轻量会话）：评估体积与启动时间，验证核心窗口管理；
  - 调研结论（宿主机 Xvfb 验证）：xfwm4 4.20 强依赖 xfconf（启动即
    `Xfconf could not be initialized` 退出），xfconf 需要 D-Bus session bus
    （dbus-daemon 使用抽象 AF_UNIX socket + SO_PASSCRED + 凭据传递）。在
    guest 内运行需先在 linuxserver 补齐 D-Bus session 所需的抽象 socket /
    SO_PASSCRED / SCM_CREDENTIALS 等 ABI，再打包 xfconfd + xfwm4 + 依赖。
    暂列后续工作。
- [ ] `cinnamon`：评估（依赖 GNOME 栈，可能过重，先做可行性调研）；
- [ ] 每个 WM 一个 E2E 脚本（`run_x11_<wm>.sh`），沿用现有约定：
  自包含 rootfs、外部 evdev 输入、`/dev/fb0` 读回 + SharedPages 校验。

## 4. Wayland 桌面

- [x] 评估 guest 内 Wayland 合成器运行环境（结论：wlroots headless 后端 +
  pixman 软件渲染可行，零内核改动）：
  - [x] headless/`wlroots` 后端：`WLR_BACKENDS=headless` + `WLR_RENDERER=pixman`
    + `WLR_HEADLESS_OUTPUTS=1`，合成器输出到内存，客户端通过
    `wl_shm`（memfd/`/dev/shm` 共享映射）+ `wlr-screencopy` 协议抓屏校验像素；
  - [x] linuxserver 补齐的 Wayland 所需 Linux ABI：
    - `memfd_create`（319）与 `/dev/shm/<name>` 共享内存对象（`MAP_SHARED`
      映射到同一组 Frame，`ftruncate`/`lseek`/`read`/`write` 支持）；
    - AF_UNIX `sendmsg`/`recvmsg` 的 `SCM_RIGHTS` fd 传递（Wayland 客户端
      连接/传 buffer fd 必需）、`MSG_DONTWAIT`、`accept4` 的
      `SOCK_NONBLOCK`/`SOCK_CLOEXEC`；`connect()` 后 socket `kind` 修正；
    - `eventfd2`（290）、`timerfd_create`（283）/`timerfd_settime`（286）、
      `signalfd4`（289）及其 epoll/poll 就绪判定；
    - `poll`/`ppoll` 阻塞等待（park 到 fd 就绪或超时）、`recvmsg`/`sendmsg`
      阻塞时按原 syscall 重新分发；
    - `fcntl(F_DUPFD/F_DUPFD_CLOEXEC)`、`flock`（73）、`fadvise64`（221）、
      `sched_getparam/setscheduler/getscheduler/priority_{min,max}`
      （143–147）、`chmod`/`mkdir` 模式记录与 `stat` 类型位规范化。
  - [x] 客户端：`tests/wlscreencopy.c`（真实 Wayland 客户端：xdg-shell toplevel
    + wl_shm 绘制 + wlr-screencopy 抓屏校验背景/前景色）。
  - [x] 输入：headless 模式下 `WLR_LIBINPUT_NO_DEVICES=1`（不依赖 libinput
    设备）；输入注入路径保持 `input-page`（X11 evdev 已有），Wayland 键盘/指针
    注入留待后续（需 wl_seat 虚拟设备或 uinput 兼容）。
- [x] `sway` E2E：`tests/run_wayland_sway.sh` → `WL_SWAY_PASS`（连续 2 次）；
- [x] `labwc` E2E：`tests/run_wayland_labwc.sh` → `WL_LABWC_PASS`；
- [x] 渲染路径：pixman 软件渲染输出到内存，客户端用 wl_shm 共享内存，零内核
  改动；virtio-gpu 硬件渲染留待后续。

## 5. 性能与体验

- [x] Xorg/Openbox 冷启动优化（实测真实 Linux 7.3.8 + QEMU/KVM 上 Xvfb ~0.5s、
  Openbox 就绪 ~50–100ms，整机到桌面 ~0.65s，作为对照基线）：
  - [x] 定位到瓶颈不在 syscall 数量本身：`LSRV_PROF` 剖析显示 `fs_calls=2584`
    花了 15.9s（每次 fs RPC 平均 6ms）——imagefs 的 `serve_server_session`
    空闲时 `sleep(1)`（10ms tick），每个请求都要等下一次 tick 才被看到。
    改为 `yield_now()` 自旋退避（每 20000 次才 sleep 1 tick），fs RPC 总耗时
    15.9s → 0.15s。
  - [x] 第二瓶颈：linuxserver 在 guest 有 parked evdev/epoll 任务时的空转轮询
    循环（实测 2.37 亿次迭代）把同一核上的 guest 任务饿死（所有 guest 任务都
    pin 在创建它的核上）。每 64 次 `yield_now()` 让出 CPU，Xorg 就绪
    32s → 2.1s，Openbox 就绪 78s → 2.1s（启动后约 30ms）。
  - [x] VFS 复用固定 256 KiB SharedBuffer（不再每次 stat/read/readdir 新建
    并销毁 SharedRegion）+ imagefs 新增 `OP_READ_AT`（0x5B，按偏移分块读），
    避免首次 open 一个 31 MB 库时分配/映射/释放 7500 页。
  - [x] 结果：单 zone Openbox 会话 139s → 4.3s；双 zone Openbox 会话
    6–8 分钟 → ~6s（`-smp 1`）。
  - [x] 测试健壮性：launcher 去掉 `-terminate`（就绪探测 connect+close 会触发
    Xorg 退出）、Xorg 用 SIGKILL 停止（避免 SIGTERM 走 CloseScreen 清空
    fbdev）；x11demo 设置 `PPosition` 让 WM 把窗口放在屏幕内、忽略 X 错误、
    等待窗口 viewable；twm 测试按实际窗口位置扫描 framebuffer 校验像素。
  - [ ] `-smp 2` 双 zone 下内核 `user exception vector 6 (kernel) -> halt`
    仍是独立的内核 bug（与本次性能无关），双 zone 暂用 `-smp 1`。
- [ ] 外部注入器支持更多事件（组合键、滚轮、多按键序列）。
- [ ] displayd / zonecomp 集成：zone 桌面切换的流畅度与帧完整性。

## 6. 回归与文档

- [ ] 所有桌面测试脚本保持自包含、可重复、并发隔离；
- [x] 回归清单（全部通过）：
  - `run_fb0_display.sh` → `FB0_DISPLAY_PASS`
  - `run_fb0_zone.sh` → `FB0_ZONE_PASS`
  - `run_display_gpu.sh` → `DISPLAY_GPU_PASS`
  - `run_x11_fb0.sh` → `X11_FB0_PASS`
  - `run_x11_evdev.sh` → `X11_EVDEV_PASS`
  - `run_x11_wm.sh` → `X11_WM_PASS`
  - `run_x11_zones.sh` → `X11_ZONES_PASS`
  - `run_x11_openbox.sh` → `X11_OB_PASS`
  - `run_x11_openbox_zones.sh` → `X11_OBZ_PASS`（`-smp 2`）
  - `run_x11_multi.sh` → `X11_MULTI_PASS`
  - `run_x11_panel.sh` → `X11_PANEL_PASS`
  - `run_x11_i3.sh` → `X11_I3_PASS`
  - `run_wayland_sway.sh` → `WL_SWAY_PASS`
  - `run_wayland_labwc.sh` → `WL_LABWC_PASS`
  - `run_desktop_tty.sh` → `DESKTOP_TTY_PASS`（5 zone 1024×768：i3/openbox/
    xfwm4/sway/labwc，私有 768 页 framebuffer，host scanout 循环切换 +
    QMP screendump 逐区颜色校验）
- [x] `run_desktop_tty.sh` 新增的 linuxserver 修复：`has_parked()`（任务停泊在
  nanosleep/epoll/poll 时，exit/fork/fault 后回到轮询循环而非阻塞
  `reply_recv_regs`，否则定时器永不触发）；`SO_PEERCRED` 返回真实
  `struct ucred`（D-Bus EXTERNAL 认证）；`fb_init` 按几何枚举最多 1024 页
  （1024×768 = 768 页）；easyrt `named_slot` 固定区间 + `cap_revoke` 释放
  server 端每次 RPC 收到的 buffer cap 副本（避免 cap 表耗尽）。
- [x] 5-zone 长跑稳定性：已定位并修复 Wayland zone 运行约 100s 后
  `malloc(): unaligned tcache chunk detected`（ld.so）的根因 —— linuxserver
  把 shm 对象（memfd / `/dev/shm`）映射的 Frame 在 `munmap`/进程退出时当作
  私有页归还 Frame pool（`Page { objid: 0, fb: false }`），该 Frame 随后被
  重新分配给别的进程堆页，而 shm 仍把同一物理页映射给多个进程，造成跨进程
  内存破坏。修复：`Page.shm` 标记（归还时跳过 pooling）、fork 时 shm 映射
  按共享（非 COW）重映射；同时修复线程 Proc 退出后被 `wait4`/`reap_waiters`
  当作子进程 `destroy_proc_space` 的地址空间误销毁。验证：5 zone 1024×768
  连续 40 张截图 / 5 个切换 cycle 无 segv、`DESKTOP_TTY_PASS`；双 Wayland
  zone 60 张截图长跑无 segv；15 个回归 E2E 全部 PASS。
- [ ] 更新 `docs/architecture.md` 中关于桌面/输入链路的说明（如有必要）。

## 7. 提交与推送约定

- 外部仓库按「内核 → easyrt → servers」顺序推送；workspace 依赖 `branch = "main"`；
- 临时诊断提交必须回退，工作区最终 clean；
- 提交用 `git -c user.name=easyos -c user.email=easyos@localhost`；
- push 走 `https_proxy=http://mihomo.infra.svc.cluster.local:7890`；
- 等待后台任务时 sleep ≤ 60 秒，不静默轮询。
