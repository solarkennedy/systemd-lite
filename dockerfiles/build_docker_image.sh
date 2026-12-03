#! /bin/sh
cargo build --target x86_64-unknown-linux-musl --release
cd target/x86_64-unknown-linux-musl/release
strip --strip-unneeded systemd-lite
strip --strip-unneeded testservice
strip --strip-unneeded testserviceclient
cd ../../..
docker build -t systemd-lite-test -f dockerfiles/Dockerfile .
