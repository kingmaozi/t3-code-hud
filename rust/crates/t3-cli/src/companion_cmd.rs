use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
use t3_companion::{
    Error, Result,
    runner::CliRunner,
    server::{Service, bind, serve, socket_dir},
};
use t3_core::FlockGuard;
pub fn run(args: &[String]) -> ExitCode {
    match start(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("t3-hub companiond: {e}");
            ExitCode::FAILURE
        }
    }
}
fn start(args: &[String]) -> Result<()> {
    let (mut socket, mut hub, mut watch, mut ready) = (None, None, None, false);
    let mut userdata = None;
    let mut args = args.iter();
    while let Some(key) = args.next() {
        match key.as_str() {
            "--socket" => socket = args.next().map(PathBuf::from),
            "--userdata-dir" => {
                userdata = Some(PathBuf::from(
                    args.next()
                        .filter(|v| !v.is_empty() && !v.starts_with("--"))
                        .ok_or(Error::Invalid)?,
                ))
            }
            "--hub-dir" => {
                hub = Some(PathBuf::from(
                    args.next()
                        .filter(|v| !v.starts_with("--"))
                        .ok_or(Error::Invalid)?,
                ))
            }
            "--watch-pid" => {
                watch = Some(
                    args.next()
                        .and_then(|v| v.parse::<i32>().ok())
                        .filter(|p| *p > 0)
                        .ok_or(Error::Invalid)?,
                )
            }
            "--ready-json" => ready = true,
            _ => return Err(Error::Invalid),
        }
    }
    let socket = socket.ok_or(Error::Invalid)?;
    let hub = hub.unwrap_or_else(crate::default_hub_dir);
    let dir = socket_dir(&socket)?;
    let _guard = FlockGuard::try_lock_exclusive_in_guard(&dir, ".companiond.lock")?;
    t3_daemon::install_signal_handlers();
    let service = Arc::new(Service::new(&hub, Arc::new(CliRunner))?);
    let listener = bind(&socket)?;
    let owned = fs::symlink_metadata(&socket)?;
    let stop = Arc::new(AtomicBool::new(false));
    service.set_shutdown(stop.clone());
    let signal = stop.clone();
    thread::Builder::new().spawn(move || {
        while !t3_daemon::signal_shutdown_requested() {
            thread::sleep(Duration::from_millis(25));
        }
        signal.store(true, Ordering::Release);
    })?;
    if let Some(dir) = userdata {
        service.set_userdata_dir(&dir);
    }
    let inspector = t3_companion::server::prewarm::spawn(service.clone(), stop.clone())?;
    let wiki = t3_companion::server::wiki_worker::spawn(service.clone(), stop.clone())?;
    let fleet = t3_companion::server::fleet::spawn(service.clone(), stop.clone())?;
    if ready {
        println!(
            "{}",
            serde_json::json!({"ok":true,"pid":std::process::id(),"socket":socket,"socketPath":socket})
        );
    }
    let result = serve(listener, service, stop.clone(), watch);
    stop.store(true, Ordering::Release);
    fleet.join().map_err(|_| Error::Unavailable)?;
    wiki.join().map_err(|_| Error::Unavailable)?;
    inspector.join().map_err(|_| Error::Unavailable)?;
    if fs::symlink_metadata(&socket).is_ok_and(|m| m.ino() == owned.ino() && m.dev() == owned.dev())
    {
        fs::remove_file(socket)?;
    }
    result
}
