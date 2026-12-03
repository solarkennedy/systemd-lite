# shouldnt need anything
FROM scratch

# expose control port
EXPOSE 8080/tcp

#ADD ./target/x86_64-unknown-linux-musl/debug/systemd-lite /systemd-lite
#ADD ./target/x86_64-unknown-linux-musl/debug/testservice /target/debug/testservice
#ADD ./target/x86_64-unknown-linux-musl/debug/testserviceclient /target/debug/testserviceclient
ADD ./target/x86_64-unknown-linux-musl/release/systemd-lite /systemd-lite
ADD ./target/x86_64-unknown-linux-musl/release/testservice /target/debug/testservice
ADD ./target/x86_64-unknown-linux-musl/release/testserviceclient /target/debug/testserviceclient

ADD ./docker_test_units /unitfiles

ENV RUST_BACKTRACE=1
ENTRYPOINT ["/systemd-lite"]

