use std::io;
use std::process::{Command, ExitStatus};

pub fn open_url(url: &str) {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        eprintln!("pet-desktop: refusing to open non-http URL");
        return;
    }

    // Some openers wait for the browser to close. Keep Wayland responsive.
    let url = url.to_owned();
    if let Err(error) = std::thread::Builder::new().spawn(move || {
        if let Err(errors) = try_openers(&url, Command::status) {
            eprintln!("pet-desktop: could not open alert link ({errors})");
        }
    }) {
        eprintln!("pet-desktop: could not start link worker: {error}");
    }
}

fn try_openers(
    url: &str,
    mut run: impl FnMut(&mut Command) -> io::Result<ExitStatus>,
) -> Result<(), String> {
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
    fn successful_handoff_sends_one_complete_argument_once() {
        let url = "https://forge.example/o/r/issues/38?a=1&b=2#issuecomment-30808";
        let mut calls = 0;
        try_openers(url, |command| {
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
        try_openers(url, |command| {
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
        let errors = try_openers(url, |_| Err(io::ErrorKind::NotFound.into())).unwrap_err();
        for program in ["xdg-open", "gio", "sensible-browser"] {
            assert!(errors.contains(program));
        }
        assert!(!errors.contains(url));
    }
}
