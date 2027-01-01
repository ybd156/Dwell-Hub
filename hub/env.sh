#!/usr/bin/env bash
# 用法：在仓库根目录执行 `source hub/env.sh`，之后可直接运行 cargo / rustc。
# 工具链全部位于工作区 .toolchain/ 下（沙箱只允许写工作区）。
_dwell_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export DWELL_ROOT="$_dwell_root"
export CARGO_HOME="$_dwell_root/.toolchain/cargo"
export RUSTUP_HOME="$_dwell_root/.toolchain/rustup"
export PATH="$_dwell_root/.toolchain/cc/bin:$CARGO_HOME/bin:$PATH"

# conda-forge 的 C 工具链作为链接器与 cc crate 的编译器
export CC_x86_64_unknown_linux_gnu="$_dwell_root/.toolchain/cc/bin/x86_64-conda-linux-gnu-cc"
export CXX_x86_64_unknown_linux_gnu="$_dwell_root/.toolchain/cc/bin/x86_64-conda-linux-gnu-c++"
export AR_x86_64_unknown_linux_gnu="$_dwell_root/.toolchain/cc/bin/x86_64-conda-linux-gnu-ar"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="$_dwell_root/.toolchain/cc/bin/x86_64-conda-linux-gnu-gcc"
unset _dwell_root
