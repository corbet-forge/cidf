//! A person's sign-in, end to end: `cargo run --example signin -- <forge address> <client id> <tokens file>`.
//!
//! Prints the address to open (`open: <url>`) on standard error, waits up to ten minutes for the browser's return, says
//! who signed in, renews the tokens once without the browser, and writes them to `<tokens file>` (mode 600) for the
//! caller's next step. The kind of forge is detected from the address.
use cidf::credential::{CredentialStore, FileStore};
use cidf::{connect, detect, renew, Renewal, SignIn};
use std::sync::Arc;
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [address, client_id, file] = &args[..] else {
        return Err("usage: signin <forge address> <client id> <tokens file>".into());
    };
    let http = Arc::new(cidf::http::Client::default());
    let forge = detect(http.as_ref(), address, None)?;
    let flow = SignIn::start(&forge, client_id)?;
    eprintln!("open: {}", flow.url());
    let tokens = flow.finish(http.as_ref(), Duration::from_secs(600))?;
    let me = connect(forge.clone(), http.clone(), Some(tokens.token())).whoami()?;
    eprintln!(
        "signed in: {} at {} ({}), renewable: {}",
        me.login,
        forge.base,
        forge.kind,
        tokens.refresh.is_some()
    );
    let renewed = match renew(
        http.as_ref(),
        &forge,
        client_id,
        tokens.refresh.as_deref().unwrap_or_default(),
    )? {
        Renewal::Renewed(t) => t,
        Renewal::Refused(r) => return Err(format!("the renewal was refused: {r:?}").into()),
    };
    let again = connect(forge.clone(), http.clone(), Some(renewed.token())).whoami()?;
    eprintln!(
        "renewed without the browser: {} (new access token: {})",
        again.login,
        renewed.access != tokens.access
    );
    let path = std::path::Path::new(file);
    let store = FileStore {
        dir: path
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .to_path_buf(),
    };
    store.save("tokens", &serde_json::to_string(&renewed)?)?;
    std::fs::rename(store.dir.join("tokens.secret"), path)?;
    Ok(())
}
