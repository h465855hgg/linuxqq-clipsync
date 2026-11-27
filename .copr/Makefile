# Copr SCM 构建入口。Copr 会执行：
#   make -f .copr/Makefile srpm outdir="<outdir>" spec="<spec>"
# 这里直接从 git 检出生成源码包，不依赖 GitHub archive 下载。

NAME    ?= linuxqq-clipsync
VERSION := $(shell sed -n 's/^Version:[[:space:]]*//p' $(or $(spec),linuxqq-clipsync.spec) | head -1)
outdir  ?= $(CURDIR)
spec    ?= linuxqq-clipsync.spec

srpm:
	git archive --format=tar.gz --prefix=$(NAME)-$(VERSION)/ \
		-o $(outdir)/$(NAME)-$(VERSION).tar.gz HEAD
	rpmbuild -bs $(spec) \
		--define "_sourcedir $(outdir)" \
		--define "_srcrpmdir $(outdir)" \
		--define "_builddir $(outdir)" \
		--define "_topdir $(outdir)"

.PHONY: srpm
