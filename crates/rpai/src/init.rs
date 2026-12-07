//! `rpai init`: interactive first-run wizard.

use std::{
    error::Error,
    fs,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
};

use rpai_core::{config, db, doctor};

fn ask(prompt: &str, default: &str) -> io::Result<String> {
    print!("{prompt} [{default}]: ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    let answer = line.trim();
    Ok(if answer.is_empty() {
        default.to_string()
    } else {
        answer.to_string()
    })
}

pub fn confirm(prompt: &str, default: bool) -> io::Result<bool> {
    yes(prompt, default)
}

fn yes(prompt: &str, default: bool) -> io::Result<bool> {
    let answer = ask(prompt, if default { "y" } else { "n" })?;
    Ok(matches!(
        answer.to_ascii_lowercase().as_str(),
        "y" | "yes" | "a" | "ano"
    ))
}

/// 24 random bytes as hex, read from the OS.
fn random_token() -> io::Result<String> {
    use io::Read;
    let mut bytes = [0u8; 24];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Escapes a value for a TOML basic string.
fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Imports an old database into the configured location, asking first.
pub fn import(path: Option<PathBuf>) -> Result<(), Box<dyn Error>> {
    let config = config::Config::load()?;
    let legacy = path.unwrap_or_else(|| PathBuf::from("rpai.db"));
    if !legacy.exists() {
        return Err(format!("{} does not exist", legacy.display()).into());
    }
    let target = PathBuf::from(&config.database_path);
    let (memories, _) = db::row_counts(&legacy)?;
    println!(
        "{} holds {memories} memories. Target: {}",
        legacy.display(),
        target.display()
    );
    if target.exists() {
        println!("The existing target is kept as <target>.pre-import.");
    }
    if !yes("Import now?", true)? {
        println!("Nothing changed.");
        return Ok(());
    }
    db::import_replace(&legacy, &target)?;
    println!("Imported. The original {} is untouched.", legacy.display());
    Ok(())
}

pub async fn run() -> Result<(), Box<dyn Error>> {
    let path = config::config_file_path();
    println!("rpai setup. Press Enter to accept the value in brackets.\n");
    if path.exists() && !yes(&format!("{} exists. Overwrite?", path.display()), false)? {
        println!("Nothing changed.");
        return Ok(());
    }

    let bot_name = ask("Assistant name", "RPAI")?;
    let user_name = ask("Your name", "user")?;
    let language = ask("Interface language (en/cs)", "en")?;
    let language = if language == "cs" { "cs" } else { "en" };

    let current = config::Config::from_source(&config::Source::default())?;
    let http = reqwest::Client::new();
    let host = ask("Ollama URL", &current.ollama.base_url)?;
    let models = doctor::installed_models(&http, host.trim_end_matches('/'))
        .await
        .unwrap_or_default();
    if models.is_empty() {
        println!("Could not list Ollama models; using defaults. Run `rpai doctor` later.");
    } else {
        println!("Installed models: {}", models.join(", "));
    }
    let chat = ask("Chat model", &current.ollama.chat_model)?;
    let curator = ask("Memory curator model", &chat)?;
    let agent = ask("Agent model", &chat)?;
    let embeddings = ask("Embedding model", &current.ollama.embedding_model)?;

    let bind = ask("Bind address", "127.0.0.1:3000")?;
    let token = if yes("Generate an access token?", !bind.starts_with("127.0.0.1"))? {
        Some(random_token()?)
    } else {
        None
    };
    let docker = yes("Run agent shell commands in a Docker sandbox?", true)?;

    let mut text = String::new();
    text.push_str("# rpai configuration. Every key can be overridden by an RPAI_* environment\n# variable, e.g. models.chat -> RPAI_MODELS_CHAT.\n\n");
    text.push_str(&format!(
        "[general]\nbot_name = {}\nuser_name = {}\nlanguage = {}\n\n",
        quote(&bot_name),
        quote(&user_name),
        quote(language)
    ));
    text.push_str(&format!("[server]\naddr = {}\n", quote(&bind)));
    if let Some(token) = &token {
        text.push_str(&format!("token = {}\n", quote(token)));
    }
    text.push_str(&format!(
        "\n[ollama]\nhost = {}\n\n[models]\nchat = {}\ncurator = {}\nagent = {}\nembeddings = {}\n\n[sandbox]\ndocker = {}\n",
        quote(&host),
        quote(&chat),
        quote(&curator),
        quote(&agent),
        quote(&embeddings),
        docker
    ));

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    write_private(&path, &text)?;
    println!("\nWrote {}", path.display());
    if let Some(token) = token {
        println!("Access token: {token}");
    }
    offer_import()?;
    println!("Next: `rpai doctor`, then `rpai serve` and `rpai tui`.");
    Ok(())
}

fn write_private(path: &Path, text: &str) -> io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    // `mode` only applies on creation; fix up an existing file too.
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(text.as_bytes())
}

/// Offers to import `./rpai.db` (or another path) when it holds data.
fn offer_import() -> Result<(), Box<dyn Error>> {
    let default = Path::new("rpai.db");
    if !default.exists() {
        return Ok(());
    }
    let (memories, _) = db::row_counts(default).unwrap_or((0, 0));
    println!("\nFound a previous database: ./rpai.db ({memories} memories).");
    let answer = ask("Import it? Enter a path, or 'n' to skip", "./rpai.db")?;
    if answer.eq_ignore_ascii_case("n") {
        return Ok(());
    }
    import(Some(PathBuf::from(answer)))
}
