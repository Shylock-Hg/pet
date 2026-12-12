use pet_audio::{Notifier, SoundConfig};
use pet_core::{
    default_state_path, load_or_recover_pet, save_pet, unix_millis, Pet, Species,
    DEFAULT_LISTEN_ADDR, DEFAULT_PET_NAME,
};
use pet_server::{spawn, ServerOptions, Service};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

const LOG_BACKLOG: usize = 32;

fn start_alert_log() -> io::Result<(mpsc::SyncSender<String>, mpsc::Receiver<()>)> {
    let (send, lines) = mpsc::sync_channel(LOG_BACKLOG);
    let (done, finished) = mpsc::channel();
    thread::Builder::new()
        .name("pet-alert-log".into())
        .spawn(move || {
            let mut out = io::stdout();
            for line in lines {
                if writeln!(out, "{line}").is_err() {
                    return;
                }
            }
            let _ = writeln!(out, "petd: bye");
            let _ = done.send(());
        })?;
    Ok((send, finished))
}

struct Options {
    listen: String,
    name: String,
    species: Species,
    state_file: Option<PathBuf>,
    persist: bool,
    token: Option<String>,
    cors: bool,
    sound: bool,
}

fn main() {
    if let Err(message) = run() {
        eprintln!("petd: {message}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let options = parse_args()?;
    let state_path = options
        .state_file
        .clone()
        .unwrap_or_else(default_state_path);
    let now = unix_millis();
    let mut pet = if options.persist {
        load_or_recover_pet(&state_path)
            .map_err(|error| format!("could not load {}: {error}", state_path.display()))?
    } else {
        None
    }
    .unwrap_or_else(|| Pet::new(options.name.clone(), now).with_species(options.species));
    pet.tick(now);

    let mut sound_config = SoundConfig::from_env();
    sound_config.enabled &= options.sound;
    let ring_notifier = Arc::new(Notifier::new(sound_config));
    let confirm_notifier = Arc::clone(&ring_notifier);
    let (log, finished) =
        start_alert_log().map_err(|error| format!("could not start alert logger: {error}"))?;
    let service = Arc::new(
        Service::new(pet)
            .with_notifier(move |alert| {
                ring_notifier.ring_alert(alert);
                // Drop the newest line if stdout falls behind or closes.
                // Never wait for log space on the ordered audio worker.
                let _ = log.try_send(format!(
                    "[{}] {}: {}",
                    alert.severity, alert.title, alert.body
                ));
            })
            .with_dismiss_notifier(move |alert| confirm_notifier.confirm(&alert.id)),
    );
    let handle = spawn(
        Arc::clone(&service),
        &options.listen,
        ServerOptions {
            token: options.token,
            cors: options.cors,
        },
    )
    .map_err(|error| format!("could not listen on {}: {error}", options.listen))?;

    let running = Arc::new(AtomicBool::new(true));
    {
        let running = Arc::clone(&running);
        ctrlc::set_handler(move || running.store(false, Ordering::SeqCst))
            .map_err(|error| format!("could not install Ctrl-C handler: {error}"))?;
    }

    println!("petd {} is awake", env!("CARGO_PKG_VERSION"));
    println!("  listen: {}", handle.url());
    if options.persist {
        println!("  state:  {}", state_path.display());
    } else {
        println!("  state:  disabled");
    }
    println!("  queued alerts are printed to stdout; Ctrl-C stops the daemon");

    let mut last_save = unix_millis();
    while running.load(Ordering::SeqCst) {
        let now = unix_millis();
        let pet = service.tick(now);
        if options.persist && now.saturating_sub(last_save) >= 5_000 {
            if let Err(error) = save_pet(&state_path, &pet) {
                eprintln!("petd: could not save state: {error}");
            }
            last_save = now;
        }
        thread::sleep(Duration::from_millis(500));
    }

    drop(handle);
    if options.persist {
        let pet = service.pet(unix_millis());
        if let Err(error) = save_pet(&state_path, &pet) {
            eprintln!("petd: could not save state on exit: {error}");
        }
    }
    drop(service);
    // Let the logger drain on a normal shutdown, even after a quick POST,
    // but an unread pipe must not hold the process open.
    let _ = finished.recv_timeout(Duration::from_millis(250));
    Ok(())
}

fn parse_args() -> Result<Options, String> {
    let mut options = Options {
        listen: std::env::var("PET_LISTEN").unwrap_or_else(|_| DEFAULT_LISTEN_ADDR.to_owned()),
        name: std::env::var("PET_NAME").unwrap_or_else(|_| DEFAULT_PET_NAME.to_owned()),
        species: std::env::var("PET_SPECIES")
            .ok()
            .and_then(|value| Species::parse(&value))
            .unwrap_or_default(),
        state_file: None,
        persist: std::env::var("PET_NO_STATE")
            .map(|v| v == "0")
            .unwrap_or(true),
        token: std::env::var("PET_API_TOKEN")
            .ok()
            .filter(|s| !s.is_empty()),
        cors: std::env::var("PET_CORS").map(|v| v != "0").unwrap_or(true),
        sound: true,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--listen" | "-l" => options.listen = args.next().ok_or("--listen needs an address")?,
            "--name" | "-n" => options.name = args.next().ok_or("--name needs a value")?,
            "--species" | "-s" => {
                let value = args.next().ok_or("--species needs cat, fox or slime")?;
                options.species =
                    Species::parse(&value).ok_or_else(|| format!("unknown species '{value}'"))?;
            }
            "--state" => {
                options.state_file = Some(PathBuf::from(args.next().ok_or("--state needs a path")?))
            }
            "--no-state" => options.persist = false,
            "--token" => options.token = args.next().filter(|s| !s.is_empty()),
            "--no-cors" => options.cors = false,
            "--no-sound" => options.sound = false,
            "--help" | "-h" => {
                print_help();
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument '{other}' (try --help)")),
        }
    }
    Ok(options)
}

fn print_help() {
    println!(
        "petd — headless virtual pet daemon\n\
         \n\
         Usage: petd [OPTIONS]\n\
         \n\
         Options:\n\
           -l, --listen ADDR     HTTP listen address [default: {DEFAULT_LISTEN_ADDR}]\n\
           -n, --name NAME       pet name [default: {DEFAULT_PET_NAME}]\n\
           -s, --species KIND    cat, fox or slime [default: cat]\n\
               --state PATH      state file [default: $XDG_STATE_HOME/pet/pet.json]\n\
               --no-state        do not read or write state\n\
               --token TOKEN     require a bearer token for API calls\n\
               --no-cors         disable CORS response headers\n\
               --no-sound        do not play a chime for new alerts\n\
           -h, --help            show this help\n"
    );
}
