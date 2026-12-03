# Dockerfiles
A collection of scripts to showcase how to build systemd-lite into a docker container

1. install_musl_target.sh: Use rustup to install the musl target
1. build_docker_image.sh: Build systemd-lite with musl, strip the binaries and make the docker image
1. run_docker_image.sh: Run the docker image 