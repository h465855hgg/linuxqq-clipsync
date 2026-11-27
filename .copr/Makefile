# Copr SCM 构建入口。Copr 会执行：
#   make -f .copr/Makefile srpm outdir="<outdir>" spec="<spec>"
# Copr 的 SRPM 构建沙箱里没有 git，所以用 tar 从工作区打包。

NAME    ?= linuxqq-clipsync
VERSION := $(shell sed -n 's/^Version:[[:space:]]*//p' $(or $(spec),linuxqq-clipsync.spec) | head -1)
outdir  ?= $(CURDIR)
spec    ?= linuxqq-clipsync.spec

srpm:
	tar --create --gzip --file=$(outdir)/$(NAME)-$(VERSION).tar.gz \
		--transform 's|^\.|$(NAME)-$(VERSION)|' \
		--exclude-vcs \
		--exclude='./target' --exclude='./.cargo-home' --exclude='./srpm' \
		--exclude='./$(NAME)-$(VERSION).tar.gz' \
		.
	rpmbuild -bs $(spec) \
		--define "_sourcedir $(outdir)" \
		--define "_srcrpmdir $(outdir)" \
		--define "_builddir $(outdir)" \
		--define "_topdir $(outdir)"

.PHONY: srpm
