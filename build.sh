#!/bin/sh
#るみチャットクライアント(Rust版)ビルド
set -e
cd "$(dirname "$0")"
cargo build --release "$@"
