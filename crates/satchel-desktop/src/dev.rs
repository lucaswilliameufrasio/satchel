use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::Command;

use crate::default_config_dir;
use crate::google::{CLIENT_FILE, Registration};

const HELP: &str = "\
Desenvolvimento local do Satchel

  cargo satchel doctor                     Confere se o cliente OAuth está disponível
  cargo satchel setup-drive <arquivo.json> Instala o cliente OAuth baixado do Google
  cargo satchel run                        Abre o app local para testar
  cargo satchel iphone                     No Mac: escolhe o iPhone, compila, instala e abre
  cargo satchel check                      Roda formatação, Clippy e testes Rust
  cargo satchel build                      Gera a build release com Google Drive";

/// Return true when the development launcher should continue into the tray.
pub fn command(args: impl Iterator<Item = OsString>) -> Result<bool, String> {
    let args: Vec<_> = args.collect();
    let path = default_config_dir().join(CLIENT_FILE);
    match args.as_slice() {
        [] => println!("{HELP}"),
        [arg] if arg == "--help" || arg == "help" => println!("{HELP}"),
        [arg] if arg == "doctor" => {
            require_drive(&path)?;
            println!(
                "Cliente OAuth disponível. Rode `cargo satchel run` para testar o login e a sincronização."
            );
        }
        [arg, source] if arg == "setup-drive" => {
            install_client(Path::new(source), &path)?;
            println!("Configuração salva em {}.", path.display());
            println!("Rode `cargo satchel run` e escolha Conectar Google Drive.");
        }
        [arg] if arg == "run" => {
            if Registration::load(&path).is_none() {
                eprintln!(
                    "Google Drive indisponível. Rode `cargo satchel doctor` para configurar."
                );
            }
            return Ok(true);
        }
        [arg] if arg == "iphone" => crate::iphone::run(&default_config_dir())?,
        [arg] if arg == "check" => {
            cargo(&["fmt", "--all", "--check"], None)?;
            cargo(&["clippy", "--all-targets", "--", "-D", "warnings"], None)?;
            cargo(&["test", "--workspace", "--", "--test-threads=1"], None)?;
        }
        [arg] if arg == "build" => {
            let registration = require_drive(&path)?;
            cargo(
                &["build", "--release", "--package", "satchel-desktop"],
                Some(&registration),
            )?;
        }
        _ => return Err("Comando inválido. Rode `cargo satchel --help`.".into()),
    }
    Ok(false)
}

fn require_drive(path: &Path) -> Result<Registration, String> {
    Registration::load(path).ok_or_else(|| {
        format!(
            "Cliente OAuth ausente ou inválido em {}.\n\
             1. No seu projeto pessoal, habilite a Google Drive API:\n\
                https://console.cloud.google.com/apis/library/drive.googleapis.com\n\
             2. Crie um cliente OAuth do tipo Aplicativo para computador e baixe o JSON:\n\
                https://console.cloud.google.com/auth/clients\n\
             3. Se o consentimento estiver em Testing, adicione sua conta como usuário de teste.\n\
             4. Rode `cargo satchel setup-drive /caminho/do/arquivo.json`.",
            path.display()
        )
    })
}

fn install_client(source: &Path, destination: &Path) -> Result<(), String> {
    let json = fs::read(source).map_err(|err| format!("Não foi possível ler o arquivo: {err}"))?;
    Registration::from_google_json(&json)
        .ok_or("Use o JSON de um cliente OAuth do tipo Aplicativo para computador.")?;
    let directory = destination.parent().expect("configuration directory");
    fs::create_dir_all(directory)
        .map_err(|err| format!("Não foi possível criar {}: {err}", directory.display()))?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = match options.open(destination) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(format!(
                "{} já existe. Se quiser trocar o cliente OAuth, mova o arquivo anterior antes de repetir.",
                destination.display()
            ));
        }
        Err(err) => return Err(format!("Não foi possível salvar a configuração: {err}")),
    };
    if let Err(err) = file.write_all(&json) {
        drop(file);
        let _ = fs::remove_file(destination);
        return Err(format!("Não foi possível gravar a configuração: {err}"));
    }
    Ok(())
}

fn cargo(args: &[&str], registration: Option<&Registration>) -> Result<(), String> {
    let mut command = Command::new(option_env!("CARGO").map_or(OsStr::new("cargo"), OsStr::new));
    command
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args(args);
    if let Some(registration) = registration {
        registration.release_build(&mut command);
    }
    let step = args[0];
    let status = command
        .status()
        .map_err(|err| format!("Não foi possível executar `cargo {step}`: {err}"))?;
    if !status.success() {
        return Err(format!("`cargo {step}` falhou ({status})."));
    }
    Ok(())
}
