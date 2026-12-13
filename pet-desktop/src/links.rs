use std::io;
use std::path::PathBuf;
use std::process::{Command, ExitStatus};

pub fn open_url(url: &str) {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        eprintln!("pet-desktop: refusing to open non-http URL");
        return;
    }

    // Some openers wait for the browser to close. Keep Wayland responsive.
    let url = url.to_owned();
    if let Err(error) = std::thread::Builder::new().spawn(move || {
        let in_service = std::env::var("SYSTEMD_EXEC_PID")
            .is_ok_and(|pid| pid == std::process::id().to_string());
        let result = try_openers(&url, needs_chrome_workaround(&url), |command| {
            if in_service {
                user_service(command).status()
            } else {
                command.status()
            }
        });
        if let Err(errors) = result {
            eprintln!("pet-desktop: could not open alert link ({errors})");
        }
    }) {
        eprintln!("pet-desktop: could not start link worker: {error}");
    }
}

// Both Flatpak and children of xdg-open can fail under the desktop unit's
// Bubblewrap-incompatible restrictions. Start the opener in its own user unit.
// Keep descendants alive after the opener exits and preserve the exit status
// for fallback decisions. The worker can wait without blocking Wayland.
fn user_service(opener: &Command) -> Command {
    let mut manager = Command::new("systemd-run");
    manager.args([
        "--user",
        "--quiet",
        "--collect",
        "--wait",
        "--property=ExitType=cgroup",
        "--description=Open pet alert link",
        "--expand-environment=no",
        "--",
    ]);
    manager.arg(opener.get_program()).args(opener.get_args());
    manager
}

// KDE can report a successful handoff before Flatpak fails to mount the
// document portal. Choose a single route before handing off the URL.
fn needs_chrome_workaround(url: &str) -> bool {
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) else {
        return false;
    };
    if !runtime.is_absolute() {
        return false;
    }
    let Ok(mount) = Command::new("findmnt")
        .arg("--mountpoint")
        .arg(runtime.join("doc"))
        .output()
    else {
        return false;
    };
    if mount.status.code() != Some(1) {
        return false;
    }

    let Some((scheme, _)) = url.split_once("://") else {
        return false;
    };
    Command::new("xdg-mime")
        .args(["query", "default", &format!("x-scheme-handler/{scheme}")])
        .output()
        .is_ok_and(|handler| {
            handler.status.success() && handler.stdout.trim_ascii() == b"com.google.Chrome.desktop"
        })
}

fn try_openers(
    url: &str,
    chrome_without_portal: bool,
    mut run: impl FnMut(&mut Command) -> io::Result<ExitStatus>,
) -> Result<(), String> {
    if chrome_without_portal {
        let mut chrome = Command::new("flatpak");
        chrome.args(["run", "--no-documents-portal", "com.google.Chrome", url]);
        match run(&mut chrome) {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => return Err(format!("flatpak: {status}")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("flatpak: {error}")),
        }
    }

    let openers: [(&str, &[&str]); 3] = [
        ("xdg-open", &[]),
        ("gio", &["open"]),
        ("sensible-browser", &[]),
    ];
    let mut errors = Vec::new();
    for (program, args) in openers {
        match run(Command::new(program).args(args).arg(url)) {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => errors.push(format!("{program}: {status}")),
            Err(error) => errors.push(format!("{program}: {error}")),
        }
    }
    Err(errors.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn service_hands_one_literal_url_to_the_user_manager() {
        let url = "https://forge.example/$USER?a=%20&b=2#issuecomment-30897";
        for (missing, expected) in [
            (
                true,
                vec![
                    "flatpak",
                    "run",
                    "--no-documents-portal",
                    "com.google.Chrome",
                    url,
                ],
            ),
            (false, vec!["xdg-open", url]),
        ] {
            let mut calls = 0;
            try_openers(url, missing, |opener| {
                calls += 1;
                let command = user_service(opener);
                assert_eq!(command.get_program(), "systemd-run");
                let args: Vec<_> = command.get_args().collect();
                assert!(args.iter().any(|arg| *arg == "--user"));
                assert!(args.iter().any(|arg| *arg == "--expand-environment=no"));
                assert_eq!(&args[args.len() - expected.len()..], expected);
                Ok(ExitStatus::from_raw(0))
            })
            .unwrap();
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn chrome_without_portal_never_hands_off_twice() {
        let url = "https://forge.example/o/r/issues/41?a=1&b=2#issuecomment-30808";
        for code in [0, 1] {
            let mut calls = 0;
            let result = try_openers(url, true, |command| {
                calls += 1;
                assert_eq!(command.get_program(), "flatpak");
                assert_eq!(
                    command.get_args().collect::<Vec<_>>(),
                    ["run", "--no-documents-portal", "com.google.Chrome", url]
                );
                Ok(ExitStatus::from_raw(code << 8))
            });
            assert_eq!(calls, 1);
            assert_eq!(result.is_ok(), code == 0);
        }
    }

    #[test]
    fn successful_handoff_sends_one_complete_argument_once() {
        let url = "https://forge.example/o/r/issues/38?a=1&b=2#issuecomment-30808";
        let mut calls = 0;
        try_openers(url, false, |command| {
            calls += 1;
            assert_eq!(command.get_program(), "xdg-open");
            assert_eq!(command.get_args().collect::<Vec<_>>(), [url]);
            Ok(ExitStatus::from_raw(0))
        })
        .unwrap();
        assert_eq!(calls, 1);
    }

    #[test]
    fn failed_exit_retries_with_full_comment_url_and_stops_on_success() {
        let url = "https://forge.example/o/r/issues/28?a=1&b=2#issuecomment-29619";
        let mut calls = Vec::new();
        try_openers(url, false, |command| {
            calls.push(
                std::iter::once(command.get_program())
                    .chain(command.get_args())
                    .map(|arg| arg.to_str().unwrap().to_owned())
                    .collect::<Vec<_>>(),
            );
            Ok(ExitStatus::from_raw(if calls.len() == 1 {
                4 << 8
            } else {
                0
            }))
        })
        .unwrap();
        assert_eq!(calls, [vec!["xdg-open", url], vec!["gio", "open", url]]);
    }

    #[test]
    fn reports_all_unavailable_openers_without_logging_the_link() {
        let url = "https://example.com/private";
        let errors = try_openers(url, false, |_| Err(io::ErrorKind::NotFound.into())).unwrap_err();
        for program in ["xdg-open", "gio", "sensible-browser"] {
            assert!(errors.contains(program));
        }
        assert!(!errors.contains(url));
    }
}
