//! The dc0 servers a person has saved, so as not to sign in every time: address, name, password and the keys of
//! projects. One file for the user of the machine. Passwords and keys are sealed by Windows for this account, elsewhere
//! the file is readable by its owner only.

mod secret;

use anyhow::{Context, Result, bail};
pub use secret::Secret;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Names the file instead of the usual place
const VARIABLE: &str = "BIGNATIVEIMPORT_SERVERS";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Server {
    pub name: String,
    pub url: String,
    pub user: String,
    pub password: Secret,
    /// By the name of the project
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keys: BTreeMap<String, Secret>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Servers {
    #[serde(default)]
    pub servers: Vec<Server>,
    #[serde(skip)]
    path: PathBuf,
}

/// The file with the saved servers
pub fn path() -> Result<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    if let Some(path) = set(VARIABLE) {
        return Ok(path);
    }
    let folder = if cfg!(windows) {
        set("APPDATA")
    } else {
        set("XDG_CONFIG_HOME").or_else(|| set("HOME").map(|home| home.join(".config")))
    };
    let folder = folder.with_context(|| format!("there is no home folder for saved servers, name a file in {VARIABLE}"))?;
    Ok(folder.join("bignativeimport").join("servers.json"))
}

/// Whether two addresses are of one server: the case of the host, a slash at the end and `/api` do not matter
pub fn same_url(one: &str, other: &str) -> bool {
    fn plain(url: &str) -> String {
        let url = url.trim().trim_end_matches('/').trim_end_matches("/api").trim_end_matches('/');
        let path = url.find("://").and_then(|at| url[at + 3..].find('/').map(|slash| at + 3 + slash)).unwrap_or(url.len());
        format!("{}{}", url[..path].to_ascii_lowercase(), &url[path..])
    }
    plain(one) == plain(other)
}

/// The host and the port, the name of a server that was not given one
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest)
}

impl Servers {
    pub fn load() -> Result<Self> {
        Self::load_from(&path()?)
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let mut servers: Self = match std::fs::read(path) {
            Ok(text) => serde_json::from_slice(&text).with_context(|| format!("{} is damaged, mend or delete it", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
        };
        servers.path = path.to_path_buf();
        Ok(servers)
    }

    /// Written beside and moved over, so that a crash does not lose what was there
    pub fn save(&self) -> Result<()> {
        let cannot = || format!("cannot write {}", self.path.display());
        if let Some(folder) = self.path.parent().filter(|folder| !folder.as_os_str().is_empty() && !folder.exists()) {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(folder).with_context(cannot)?;
        }
        let beside = self.path.with_extension(format!("{}.tmp", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&beside).with_context(cannot)?;
        file.write_all(&serde_json::to_vec_pretty(self)?).with_context(cannot)?;
        file.sync_all().with_context(cannot)?;
        drop(file);
        std::fs::rename(&beside, &self.path).with_context(cannot)
    }

    pub fn get(&self, name: &str) -> Option<&Server> {
        self.servers.iter().find(|server| server.name.eq_ignore_ascii_case(name))
    }

    /// The saved servers that `selector`, a name or an address, means
    pub fn matching(&self, selector: &str) -> Vec<&Server> {
        match self.get(selector) {
            Some(server) => vec![server],
            None => self.servers.iter().filter(|server| same_url(&server.url, selector)).collect(),
        }
    }

    /// Saves a server and returns its name. Without a name the one already saved for this address and user is updated.
    /// The keys stay while the address is the same.
    pub fn add(&mut self, name: Option<&str>, url: &str, user: &str, password: &str) -> Result<String> {
        let known = self.servers.iter().find(|server| server.user == user && same_url(&server.url, url));
        let name = match name {
            Some(name) if name.trim().is_empty() || name.contains("://") => bail!("\"{name}\" cannot be the name of a server"),
            Some(name) => name.trim().to_string(),
            None => match known {
                Some(server) => server.name.clone(),
                None => {
                    let host = host(url);
                    let mut name = host.to_string();
                    let mut number = 2;
                    while self.get(&name).is_some() {
                        name = format!("{host}-{number}");
                        number += 1;
                    }
                    name
                }
            },
        };
        let server = Server {
            name: name.clone(),
            url: url.to_string(),
            user: user.to_string(),
            password: Secret::seal(password)?,
            keys: BTreeMap::new(),
        };
        match self.servers.iter_mut().find(|old| old.name.eq_ignore_ascii_case(&name)) {
            Some(old) => {
                let keys = if same_url(&old.url, url) { std::mem::take(&mut old.keys) } else { BTreeMap::new() };
                *old = Server { keys, ..server };
            }
            None => self.servers.push(server),
        }
        Ok(name)
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.servers.len();
        self.servers.retain(|server| !server.name.eq_ignore_ascii_case(name));
        self.servers.len() < before
    }

    pub fn set_key(&mut self, name: &str, project: &str, key: &str) -> Result<()> {
        let sealed = Secret::seal(key)?;
        let Some(server) = self.servers.iter_mut().find(|server| server.name.eq_ignore_ascii_case(name)) else {
            bail!("no saved server \"{name}\"");
        };
        server.keys.insert(project.trim().to_string(), sealed);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
