use pet_alert::{AlertRequest, Severity};
use pet_client::{Client, ClientError};
use pet_core::Action;
use serde_json::Value;
use std::io::Read;

fn main() {
    if let Err(error) = run() {
        eprintln!("petctl: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut url = None;
    let mut token = None;

    // Global options may appear before the command.
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--url" | "-u" => {
                if index + 1 >= args.len() {
                    return Err("--url needs a value".into());
                }
                url = Some(args.remove(index + 1));
                args.remove(index);
            }
            "--token" | "-t" => {
                if index + 1 >= args.len() {
                    return Err("--token needs a value".into());
                }
                token = Some(args.remove(index + 1));
                args.remove(index);
            }
            "--help" | "-h" => {
                print_help();
                return Ok(());
            }
            _ => index += 1,
        }
    }

    let client = Client::from_options(url, token);
    let command = args.first().map(String::as_str).unwrap_or("help");
    let rest = &args[args.len().min(1)..];
    match command {
        "help" => print_help(),
        "health" => print_json(client.health())?,
        "state" | "status" => print_json(client.state())?,
        "alerts" => print_json(client.get("/v1/alerts"))?,
        "history" => print_json(client.history())?,
        "interact" | "do" => {
            let action = rest.first().ok_or_else(|| {
                "usage: petctl interact <feed|play|cuddle|sleep|wake|clean|dance>".to_owned()
            })?;
            let action =
                Action::parse(action).ok_or_else(|| format!("unknown action '{action}'"))?;
            print_json(client.interact(action))?;
        }
        "dismiss" => {
            let id = rest
                .first()
                .ok_or_else(|| "usage: petctl dismiss <alert-id>".to_owned())?;
            print_json(client.dismiss(id))?;
        }
        "dismiss-oldest" | "next" => print_json(client.dismiss_oldest())?,
        "clear" => print_json(client.clear())?,
        "alert" | "notify" => {
            let request = parse_alert(rest)?;
            print_json(client.alert(&request))?;
        }
        "demo" => {
            for (title, body, severity) in [
                ("Build finished", "All 42 checks passed!", Severity::Success),
                ("Battery low", "Time to find a charger.", Severity::Warning),
                (
                    "Water break",
                    "You have been coding for 90 minutes.",
                    Severity::Info,
                ),
            ] {
                let request = AlertRequest {
                    title: title.into(),
                    body: body.into(),
                    severity,
                    source: Some("petctl demo".into()),
                    url: None,
                    ttl_seconds: Some(30),
                };
                print_json(client.alert(&request))?;
                std::thread::sleep(std::time::Duration::from_millis(350));
            }
        }
        other => return Err(format!("unknown command '{other}' (try --help)")),
    }
    Ok(())
}

fn parse_alert(args: &[String]) -> Result<AlertRequest, String> {
    let mut request = AlertRequest::default();
    let mut text = Vec::new();
    let mut stdin = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--title" | "-T" => {
                request.title = next(args, &mut index, "--title")?;
            }
            "--body" | "-b" => {
                request.body = next(args, &mut index, "--body")?;
            }
            "--severity" | "-s" => {
                let value = next(args, &mut index, "--severity")?;
                request.severity =
                    Severity::parse(&value).ok_or_else(|| format!("unknown severity '{value}'"))?;
            }
            "--ttl" => {
                let value = next(args, &mut index, "--ttl")?;
                request.ttl_seconds = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| "ttl must be a number of seconds".to_owned())?,
                );
            }
            "--source" => {
                request.source = Some(next(args, &mut index, "--source")?);
            }
            "--link" | "--open" => {
                request.url = Some(next(args, &mut index, "--link")?);
            }
            "--stdin" => stdin = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown alert option '{flag}'"));
            }
            value => text.push(value.to_owned()),
        }
        index += 1;
    }
    if stdin {
        let mut input = String::new();
        std::io::stdin()
            .read_to_string(&mut input)
            .map_err(|error| format!("could not read stdin: {error}"))?;
        if !input.trim().is_empty() {
            request.body = input.trim_end().to_owned();
        }
    }
    if !text.is_empty() {
        let text = text.join(" ");
        if request.body.is_empty() {
            request.body = text;
        } else if request.title.is_empty() {
            request.title = text;
        }
    }
    if request.title.is_empty() && request.body.is_empty() {
        return Err("alert needs text, --title, --body or --stdin".into());
    }
    Ok(request)
}

fn next(args: &[String], index: &mut usize, flag: &str) -> Result<String, String> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("{flag} needs a value"))
}

fn print_json(value: Result<Value, ClientError>) -> Result<(), String> {
    let value = value.map_err(|error| error.to_string())?;
    println!(
        "{}",
        serde_json::to_string_pretty(&value).map_err(|error| error.to_string())?
    );
    Ok(())
}

fn print_help() {
    println!(
        "petctl — talk to a running pet\n\
         \n\
         Usage: petctl [--url URL] [--token TOKEN] <COMMAND>\n\
         \n\
         Commands:\n\
           health                     check the alert API\n\
           state                      show pet + active alerts as JSON\n\
           alerts                     list active alerts\n\
           history                    list dismissed/expired alerts\n\
           alert <text> [OPTIONS]     show an alert\n\
             -T, --title TITLE        bold title\n\
             -b, --body BODY          detail text\n\
             -s, --severity LEVEL     info|success|warning|error\n\
                 --ttl SECONDS        how long to display (1..86400)\n\
                 --source NAME        source label\n\
                 --link, --open URL    open URL when the bubble is clicked\n\
                 --stdin              read the body from stdin\n\
           interact <action>          feed|play|cuddle|sleep|wake|clean|dance\n\
           dismiss <id>               dismiss one alert\n\
           dismiss-oldest             dismiss the oldest alert\n\
           clear                      dismiss every alert\n\
           demo                       send three sample alerts\n\
         \n\
         Environment: PET_URL (default http://127.0.0.1:47831), PET_API_TOKEN\n"
    );
}
