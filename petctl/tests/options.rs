use pet_server::{spawn, ServerOptions, Service};
use std::process::Command;
use std::sync::Arc;

#[test]
fn url_and_token_are_independent_of_order_and_source() {
    let server = spawn(
        Arc::new(Service::default_pet()),
        "127.0.0.1:0",
        ServerOptions {
            token: Some("test-token".into()),
            cors: false,
        },
    )
    .unwrap();
    let url = format!("{}/", server.url());
    for (args, env_token) in [
        (vec!["--token", "test-token", "--url", &url], "unused"),
        (vec!["--url", &url, "--token", "test-token"], "unused"),
        (vec!["--url", &url], "test-token"),
        (vec![], "test-token"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_petctl"))
            .env("PET_URL", if args.is_empty() { &url } else { "unused" })
            .env("PET_API_TOKEN", env_token)
            .args(args)
            .arg("state")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
