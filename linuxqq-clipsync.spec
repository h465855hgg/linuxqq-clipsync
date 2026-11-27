Name:           linuxqq-clipsync
Version:        0.1.0
Release:        3%{?dist}
Summary:        Clipboard bridge between X11 and Wayland for LinuxQQ

License:        MIT
URL:            https://github.com/h465855hgg/linuxqq-clipsync
# 由 .copr/Makefile 从 git 检出生成；手工构建时请先执行：
#   make -f .copr/Makefile srpm
Source0:        %{name}-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust-packaging
BuildRequires:  systemd-rpm-macros
Requires:       wl-clipboard
Requires:       xclip
ExclusiveArch:  %{rust_arches}

%description
linuxqq-clipsync synchronizes the X11 and Wayland clipboards to work around
clipboard interoperability issues when LinuxQQ runs on Wayland.

%prep
%autosetup -n %{name}-%{version}
%cargo_prep

%generate_buildrequires
%cargo_generate_buildrequires

%build
%cargo_build

%install
%cargo_install
install -Dpm0644 linuxqq-clipsync.service %{buildroot}%{_userunitdir}/linuxqq-clipsync.service

%files
%license LICENSE
%doc README.md
%{_bindir}/linuxqq-clipsync
%{_userunitdir}/linuxqq-clipsync.service

%changelog
* Fri Nov 27 2026 h465855hgg <3382198490@qq.com> - 0.1.0-3
- Point the COPR instructions at hrrzt/linuxqq-clipsync

* Fri Nov 27 2026 h465855hgg <3382198490@qq.com> - 0.1.0-2
- Prefer image targets so QQ images/GIFs are no longer synced as file paths
- Keep the X11 clipboard usable when mutter's Xwayland bridge takes ownership
- Preserve GIF animation by syncing the .gif file and re-asserting it on X11
- Retry clipboard reads and quiet transient TARGETS failures

* Sun May 24 2026 W-874 <1317825684@qq.com> - 0.1.0-1
- Initial COPR package
