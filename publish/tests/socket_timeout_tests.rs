//! Runs in its own process, as the socket timeout is global to the Python interpreter.

use std::time::Duration;

#[test]
fn opening_a_branch_on_a_stalled_server_times_out() {
    breezyshim::init();
    janitor_publish::set_socket_timeout(Duration::from_secs(1)).unwrap();

    // Accept connections and never answer.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/repo", listener.local_addr().unwrap());
    std::thread::spawn(move || listener.incoming().collect::<Vec<_>>());

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(breezyshim::branch::open_as_generic(url.as_str()).is_err()));
    assert!(rx
        .recv_timeout(Duration::from_secs(30))
        .expect("still waiting for the stalled server after 30 s"));
}
