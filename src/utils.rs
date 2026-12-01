// Core utility functions migrated from py/janitor/__init__.py

use std::collections::HashMap;

/// The version of the janitor package
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Split environment variables from a command string.
///
/// This function parses a command string that may start with environment variable
/// assignments (in the form KEY=VALUE) and separates them from the actual command.
///
/// # Arguments
/// * `command` - The command string to parse
///
/// # Returns
/// A tuple containing (environment_variables, remaining_command)
///
/// # Examples
/// ```
/// use janitor::utils::splitout_env;
/// use std::collections::HashMap;
///
/// let (env, cmd) = splitout_env("FOO=bar BAZ=qux echo hello");
/// assert_eq!(env.get("FOO"), Some(&"bar".to_string()));
/// assert_eq!(env.get("BAZ"), Some(&"qux".to_string()));
/// assert_eq!(cmd, "echo hello");
/// ```
pub fn splitout_env(command: &str) -> (HashMap<String, String>, String) {
    // Use shlex to properly split the command while respecting quotes
    let args = match shlex::split(command) {
        Some(args) => args,
        None => {
            // If shlex parsing fails, return empty env and original command
            return (HashMap::new(), command.to_string());
        }
    };

    let split = args
        .iter()
        .position(|arg| !arg.contains('='))
        .unwrap_or(args.len());
    let mut env_args = args;
    let remaining_args = env_args.split_off(split);
    let env = env_args
        .iter()
        .filter_map(|arg| arg.split_once('='))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect::<HashMap<_, _>>();

    // Reconstruct the remaining command
    let remaining_command = if remaining_args.is_empty() {
        String::new()
    } else {
        shlex::try_join(remaining_args.iter().map(|s| s.as_str()))
            .unwrap_or_else(|_| remaining_args.join(" "))
    };

    (env, remaining_command)
}

/// Get the default user agent string for HTTP requests
pub fn default_user_agent() -> String {
    format!("janitor/{}", VERSION)
}

/// Get a service-specific user agent string
pub fn service_user_agent(service_name: &str) -> String {
    format!("janitor-{}/{}", service_name, VERSION)
}

/// Override the User-Agent used by Python-backed HTTP clients.
///
/// Mirrors `py/janitor/__init__.set_user_agent`. Breezy 3.4 sends its HTTP
/// requests through dromedary and takes the value through
/// `breezy.transport.set_user_agent`. Breezy 3.3 has no such function, so
/// the value goes into `breezy.transport.http.default_user_agent` and the
/// default headers of its urllib handler. Either way an `urllib.request`
/// opener with the same header is installed. The Rust ArtifactManager
/// implementations that shell out to breezy (via breezyshim) pick this up
/// transparently.
///
/// `None` restores the default `janitor/{version}` string.
pub fn set_user_agent(user_agent: Option<&str>) -> pyo3::PyResult<()> {
    use pyo3::prelude::*;
    use pyo3::types::PyTuple;

    let ua = user_agent
        .map(String::from)
        .unwrap_or_else(default_user_agent);

    Python::attach(|py| {
        let transport = py.import("breezy.transport")?;
        if transport.hasattr("set_user_agent")? {
            transport.call_method1("set_user_agent", (ua.as_str(),))?;
        } else {
            let http = py.import("breezy.transport.http")?;
            let make_default = PyModule::from_code(
                py,
                std::ffi::CString::new("def make(v):\n    return lambda: v\n")
                    .unwrap()
                    .as_c_str(),
                std::ffi::CString::new("_janitor_ua.py").unwrap().as_c_str(),
                std::ffi::CString::new("_janitor_ua").unwrap().as_c_str(),
            )?;
            let closure = make_default.getattr("make")?.call1((ua.as_str(),))?;
            http.setattr("default_user_agent", closure)?;

            let urllib_http = py.import("breezy.transport.http.urllib")?;
            let handler = urllib_http.getattr("AbstractHTTPHandler")?;
            let defaults = handler.getattr("_default_headers")?;
            defaults.set_item("User-agent", ua.as_str())?;
        }

        let urllib_request = py.import("urllib.request")?;
        let opener = urllib_request.call_method0("build_opener")?;
        let header = PyTuple::new(py, ["User-agent", ua.as_str()])?;
        opener.setattr("addheaders", vec![header])?;
        urllib_request.call_method1("install_opener", (opener,))?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_splitout_env_no_env() {
        let (env, cmd) = splitout_env("echo hello world");
        assert!(env.is_empty());
        assert_eq!(cmd, "echo hello world");
    }

    #[test]
    fn test_splitout_env_single_env() {
        let (env, cmd) = splitout_env("FOO=bar echo hello");
        assert_eq!(env.get("FOO"), Some(&"bar".to_string()));
        assert_eq!(cmd, "echo hello");
    }

    #[test]
    fn test_splitout_env_multiple_env() {
        let (env, cmd) = splitout_env("FOO=bar BAZ=qux echo hello world");
        assert_eq!(env.get("FOO"), Some(&"bar".to_string()));
        assert_eq!(env.get("BAZ"), Some(&"qux".to_string()));
        assert_eq!(cmd, "echo hello world");
    }

    #[test]
    fn test_splitout_env_quoted_values() {
        let (env, cmd) = splitout_env(r#"FOO="bar baz" echo hello"#);
        assert_eq!(env.get("FOO"), Some(&"bar baz".to_string()));
        assert_eq!(cmd, "echo hello");
    }

    #[test]
    fn test_splitout_env_equals_in_value() {
        let (env, cmd) = splitout_env("URL=http://example.com/path?a=b echo test");
        assert_eq!(
            env.get("URL"),
            Some(&"http://example.com/path?a=b".to_string())
        );
        assert_eq!(cmd, "echo test");
    }

    #[test]
    fn test_splitout_env_only_env() {
        let (env, cmd) = splitout_env("FOO=bar BAZ=qux");
        assert_eq!(env.get("FOO"), Some(&"bar".to_string()));
        assert_eq!(env.get("BAZ"), Some(&"qux".to_string()));
        assert_eq!(cmd, "");
    }

    #[test]
    fn test_splitout_env_empty_command() {
        let (env, cmd) = splitout_env("");
        assert!(env.is_empty());
        assert_eq!(cmd, "");
    }

    #[test]
    fn test_splitout_env_equals_in_command() {
        let (env, cmd) = splitout_env("FOO=bar echo a=b");
        assert_eq!(env.get("FOO"), Some(&"bar".to_string()));
        // The shlex library quotes arguments containing = which is correct behavior
        assert!(cmd == "echo a=b" || cmd == "echo 'a=b'");
    }

    #[test]
    fn test_user_agent_functions() {
        let default_ua = default_user_agent();
        assert!(default_ua.starts_with("janitor/"));
        assert!(default_ua.contains(VERSION));

        let service_ua = service_user_agent("runner");
        assert!(service_ua.starts_with("janitor-runner/"));
        assert!(service_ua.contains(VERSION));
    }

    /// Serve HTTP on a local port and report the User-Agent header of every request.
    fn user_agent_server() -> (String, std::sync::mpsc::Receiver<Option<String>>) {
        use std::io::{BufRead, BufReader, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut user_agent = None;
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("user-agent") {
                            user_agent = Some(value.trim().to_string());
                        }
                    }
                }
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .unwrap();
                if tx.send(user_agent).is_err() {
                    break;
                }
            }
        });
        (url, rx)
    }

    #[test]
    fn set_user_agent_reaches_breezy_and_urllib_requests() {
        use pyo3::prelude::*;

        let (url, seen) = user_agent_server();
        let next_user_agent = || {
            seen.recv_timeout(std::time::Duration::from_secs(30))
                .expect("no request reached the server")
        };
        let breezy_get = || {
            Python::attach(|py| {
                let transport = py
                    .import("breezy.transport")
                    .unwrap()
                    .call_method1("get_transport_from_url", (url.as_str(),))
                    .unwrap();
                let body: Vec<u8> = transport
                    .call_method1("get_bytes", ("file",))
                    .unwrap()
                    .extract()
                    .unwrap();
                assert_eq!(body, b"ok");
            })
        };
        let urllib_get = || {
            Python::attach(|py| {
                let response = py
                    .import("urllib.request")
                    .unwrap()
                    .call_method1("urlopen", (format!("{url}file"),))
                    .unwrap();
                let body: Vec<u8> = response.call_method0("read").unwrap().extract().unwrap();
                response.call_method0("close").unwrap();
                assert_eq!(body, b"ok");
            })
        };

        set_user_agent(Some("janitor-test/1.2.3")).expect("set_user_agent failed");
        breezy_get();
        assert_eq!(next_user_agent().as_deref(), Some("janitor-test/1.2.3"));
        urllib_get();
        assert_eq!(next_user_agent().as_deref(), Some("janitor-test/1.2.3"));

        set_user_agent(None).expect("set_user_agent failed");
        breezy_get();
        assert_eq!(next_user_agent(), Some(default_user_agent()));
        urllib_get();
        assert_eq!(next_user_agent(), Some(default_user_agent()));
    }
}
