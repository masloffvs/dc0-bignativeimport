//! Which server to send to and with what: what was given on the command line, what is saved, and what has to be asked.

use anyhow::{Context, Result, bail};
use bignativeimport::client::{Client, WrongPassword};
use bignativeimport::servers::{Server, Servers};
use std::io::{IsTerminal, Write};

/// The server of a command and, if it is a saved one, what is saved about it
pub struct Target {
    pub url: String,
    pub saved: Option<Server>,
}

/// Whether there is somebody to answer questions
pub fn interactive() -> bool {
    std::io::stdin().is_terminal()
}

pub fn ask(question: &str) -> Result<String> {
    eprint!("{question}");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    if std::io::stdin().read_line(&mut answer)? == 0 {
        bail!("there is no answer to read");
    }
    Ok(answer.trim().to_string())
}

pub fn ask_secret(question: &str) -> Result<String> {
    rpassword::prompt_password(question).context("cannot read it from the terminal")
}

fn list(servers: &[&Server]) -> String {
    let lines: Vec<String> = servers
        .iter()
        .enumerate()
        .map(|(number, server)| format!("  {}) {}  {} ({})", number + 1, server.name, server.url, server.user))
        .collect();
    lines.join("\n")
}

/// One of several, never by default: rows in the wrong server are not easily taken back
fn choose(servers: &[&Server]) -> Result<Server> {
    if !interactive() {
        let names: Vec<&str> = servers.iter().map(|server| server.name.as_str()).collect();
        bail!("several saved servers fit, name one with --server: {}", names.join(", "));
    }
    eprintln!("Saved servers:\n{}", list(servers));
    loop {
        let answer = ask(&format!("Which one? [1-{}] ", servers.len()))?;
        let chosen = answer.parse::<usize>().ok().and_then(|number| number.checked_sub(1)).and_then(|at| servers.get(at));
        let chosen = chosen.or_else(|| servers.iter().find(|server| server.name.eq_ignore_ascii_case(&answer)));
        if let Some(server) = chosen {
            return Ok((*server).clone());
        }
    }
}

/// `given` is an address or the name of a saved server; without it the saved ones are offered
pub fn target(given: Option<&str>, user: Option<&str>) -> Result<Target> {
    let servers = Servers::load()?;
    let found: Vec<&Server> = match given {
        Some(given) => servers.matching(given),
        None => servers.servers.iter().collect(),
    };
    // An address may be saved for several users
    let of_user: Vec<&Server> = found.iter().copied().filter(|server| user.is_none_or(|user| server.user == user)).collect();
    let found = if of_user.is_empty() { found } else { of_user };
    let saved = match found.as_slice() {
        [] => None,
        [only] => {
            if given.is_none() {
                eprintln!("Server: {} ({}, {})", only.name, only.url, only.user);
            }
            Some((*only).clone())
        }
        several => Some(choose(several)?),
    };
    let url = match (&saved, given) {
        (Some(server), _) => server.url.clone(),
        (None, Some(given)) if given.contains("://") => given.to_string(),
        (None, Some(given)) => bail!("no saved server \"{given}\"; an address starts with http:// or https://"),
        (None, None) => bail!("which server? give --server <url>, or save one once with `bignativeimport server add <url>`"),
    };
    Ok(Target { url, saved })
}

/// A session and, when the person typed the password of a server that is not saved, what to save
pub struct SignedIn {
    pub cookie: String,
    pub fresh: Option<(String, String)>,
}

pub fn sign_in(client: &Client, target: &Target, user: Option<&str>) -> Result<SignedIn> {
    let user = match user.map(str::to_string).or_else(|| target.saved.as_ref().map(|server| server.user.clone())) {
        Some(user) => user,
        None if interactive() => ask("Your name in the dc0 console: ")?,
        None => bail!("give your name in the dc0 console with --user"),
    };
    let saved = target.saved.as_ref().filter(|server| server.user == user);
    let given = std::env::var("DC0_PASSWORD").ok();
    let prompt = || ask_secret(&format!("Password of {user}: ")).context("set DC0_PASSWORD");
    let (password, from_store) = match (&given, saved) {
        (Some(password), _) => (password.clone(), false),
        (None, Some(server)) => (server.password.open()?, true),
        (None, None) => (prompt()?, false),
    };

    match client.sign_in(&user, &password) {
        Ok(cookie) => {
            let typed = given.is_none() && !from_store;
            let fresh = (typed && target.saved.is_none()).then_some((user, password));
            Ok(SignedIn { cookie, fresh })
        }
        // It was changed in the console since it was saved
        Err(error) if from_store && error.is::<WrongPassword>() && interactive() => {
            eprintln!("The saved password is not taken any more.");
            let password = prompt()?;
            let cookie = client.sign_in(&user, &password)?;
            if let Some(server) = saved {
                let mut servers = Servers::load()?;
                servers.add(Some(&server.name), &server.url, &user, &password)?;
                servers.save()?;
            }
            Ok(SignedIn { cookie, fresh: None })
        }
        Err(error) => Err(error),
    }
}

/// Offers to save a server that the person has just signed in to, and returns its name
pub fn remember(url: &str, user: &str, password: &str) -> Result<Option<String>> {
    if !interactive() || !ask("Remember this server and password? [y/N] ")?.eq_ignore_ascii_case("y") {
        return Ok(None);
    }
    let mut servers = Servers::load()?;
    let name = servers.add(None, url, user, password)?;
    servers.save()?;
    eprintln!("Saved as \"{name}\".");
    Ok(Some(name))
}

/// Saves a key of a project, says so, and does not stop the command if it cannot
pub fn save_key(server: &str, project: &str, key: &str) -> bool {
    let save = || {
        let mut servers = Servers::load()?;
        servers.set_key(server, project, key)?;
        servers.save()
    };
    match save() {
        Ok(()) => true,
        Err(error) => {
            eprintln!("warning: the key is not saved: {error:#}");
            false
        }
    }
}

/// The key to send rows of a project with: the saved one while the server takes it, otherwise asked for once
pub fn project_key(client: &Client, target: &Target, project: &str, table: &str, actor: &str) -> Result<String> {
    let saved = target.saved.as_ref().and_then(|server| server.keys.get(project));
    if let Some(saved) = saved {
        let key = saved.open()?;
        // No answer is not a refusal: the import itself waits for a server
        if client.check_key(table, &key, actor) != Some(false) {
            return Ok(key);
        }
        eprintln!("The saved key of the project \"{project}\" is not taken any more.");
    }
    if !interactive() {
        bail!("there is no key of the project \"{project}\": give --key or DC0_KEY, or save it with `bignativeimport server key <name> {project}`");
    }
    let key = ask_secret(&format!("Key of the project \"{project}\" (dc0_..., `apply` or the console shows it once): "))?;
    let key = key.trim().to_string();
    match client.check_key(table, &key, actor) {
        Some(false) => bail!("dc0 does not take this key"),
        Some(true) => {
            if let Some(server) = &target.saved
                && save_key(&server.name, project, &key)
            {
                eprintln!("Saved for \"{}\".", server.name);
            }
        }
        None => {}
    }
    Ok(key)
}
