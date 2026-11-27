# Linuxqq-Clipsync

> [!IMPORTANT]
> **上游原项目已停止维护，由 [linuxqq-wayland-fix](https://github.com/SHORiN-KiWATA/linuxqq-wayland-fix) 接替**，它同时修复了 QQ 在 Wayland 下的剪贴板、屏幕共享和共享电脑声音。
>
> 迁移：
>
> ```
> systemctl --user disable --now linuxqq-clipsync
> yay -S linuxqq-wayland-fix-git
> ```
>
> AUR 上的 `linuxqq-clipsync-git` 已改为过渡包，正常更新也会自动装上 `linuxqq-wayland-fix-git`。之后从应用菜单打开「QQ（Wayland修复版）」即可。
>
> 本 fork 保留内置 X11 剪贴板监听和 Fedora / COPR 打包支持，不依赖 `clipnotify`。

通过同步 X11 和 Wayland 剪贴板的方式修复 Linuxqq 以 Wayland 运行时的剪贴板异常。

## 依赖

`xclip` `wl-clipboard`

## 安装

- Arch Linux

    ```
    yay -S linuxqq-clipsync-git
    ```

    注意：此 AUR 包现在会迁移到上游的新项目，不再安装本 fork。

- Fedora / COPR

    ```
    sudo dnf copr enable walker874/linuxqq-clipsync
    sudo dnf install linuxqq-clipsync
    ```

## 自建 COPR

仓库自带 `.copr/Makefile`，Copr 用 `make_srpm` 方式直接从 git 检出生成 SRPM（不需要预先上传 tarball）。

已有项目（`walker874/linuxqq-clipsync`）直接触发一次构建：

```bash
copr-cli buildscm walker874/linuxqq-clipsync \
  --clone-url https://github.com/h465855hgg/linuxqq-clipsync \
  --commit main \
  --spec linuxqq-clipsync.spec \
  --method make_srpm
```

新建自己的项目：

```bash
copr-cli create linuxqq-clipsync \
  --chroot fedora-45-x86_64 --chroot fedora-45-aarch64 \
  --chroot fedora-44-x86_64 --chroot fedora-44-aarch64 \
  --description "X11 <-> Wayland clipboard bridge for LinuxQQ"

copr-cli buildscm linuxqq-clipsync \
  --clone-url https://github.com/h465855hgg/linuxqq-clipsync \
  --commit main \
  --spec linuxqq-clipsync.spec \
  --method make_srpm
```

本地生成 SRPM（本地需要 `rpmbuild`，构建时需要 `rust-packaging`）：

```bash
make -f .copr/Makefile srpm outdir=./srpm
```

`copr-cli` 的 API token 在 <https://copr.fedorainfracloud.org/api/> 获取，保存到 `~/.config/copr`。

## 使用方法

运行 `linuxqq-clipsync` 命令即可，也可以使用 systemd 服务。

```
systemctl enable --user linuxqq-clipsync
```
