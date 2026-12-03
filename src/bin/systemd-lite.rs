fn main() {
    let exec_name = std::env::args()
        .next()
        .expect("could not get executable name from args");
    if exec_name.ends_with("exec_helper") {
        systemd_lite::entrypoints::run_exec_helper();
    } else if exec_name.ends_with("systemd-lite") {
        systemd_lite::entrypoints::run_service_manager();
    } else {
        eprintln!(
            "Can only start as systemd-lite or exec_helper. Was: {}",
            exec_name
        )
    }
}
