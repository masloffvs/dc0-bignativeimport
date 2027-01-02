use super::*;

fn temporary(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("bignativeimport-servers-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    folder.join("inside").join("servers.json")
}

#[test]
fn addresses_of_one_server() {
    assert!(same_url("http://Dc0.Local/", "http://dc0.local/api"));
    assert!(same_url("HTTP://host:8080/api/", "http://host:8080"));
    assert!(!same_url("http://host", "https://host"));
    assert!(!same_url("http://host:8080", "http://host"));
    // A path keeps its case
    assert!(!same_url("http://host/A", "http://host/a"));
}

#[test]
fn saved_and_read_again() {
    let path = temporary("round");
    let mut servers = Servers::load_from(&path).unwrap();
    assert!(servers.servers.is_empty());
    assert_eq!(servers.add(None, "http://10.0.0.1", "admin", "пароль with space").unwrap(), "10.0.0.1");
    servers.set_key("10.0.0.1", " crm ", "dc0_secret").unwrap();
    servers.save().unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    // Windows seals them, elsewhere only the rights of the file protect them
    if cfg!(windows) {
        assert!(!text.contains("dc0_secret") && !text.contains("with space"), "{text}");
    }
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).unwrap().permissions()) & 0o777, 0o600);

    let servers = Servers::load_from(&path).unwrap();
    let server = servers.get("10.0.0.1").unwrap();
    assert_eq!(server.password.open().unwrap(), "пароль with space");
    assert_eq!(server.keys["crm"].open().unwrap(), "dc0_secret");
    assert_eq!(format!("{:?}", server.password), "Secret(..)");
    std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
}

#[test]
fn names_and_updates() {
    let mut servers = Servers::default();
    servers.add(None, "http://host", "admin", "one").unwrap();
    servers.set_key("host", "crm", "dc0_one").unwrap();
    // The same address and user: the password is new, the keys stay
    assert_eq!(servers.add(None, "http://HOST/", "admin", "two").unwrap(), "host");
    assert_eq!(servers.servers.len(), 1);
    assert_eq!(servers.get("HOST").unwrap().password.open().unwrap(), "two");
    assert_eq!(servers.get("host").unwrap().keys.len(), 1);
    // Another user of it is another entry
    assert_eq!(servers.add(None, "http://host", "ivan", "three").unwrap(), "host-2");
    assert_eq!(servers.matching("http://host/api").len(), 2);
    assert_eq!(servers.matching("host-2")[0].user, "ivan");
    // A name that now means another server forgets the keys of the old one
    servers.add(Some("host"), "http://other", "admin", "one").unwrap();
    assert!(servers.get("host").unwrap().keys.is_empty());
    assert!(servers.add(Some("http://x"), "http://x", "a", "b").is_err());
    assert!(servers.remove("host") && !servers.remove("host"));
    assert!(servers.set_key("host", "crm", "dc0_x").is_err());
}
