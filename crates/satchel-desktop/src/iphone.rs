//! `cargo satchel iphone`: pick a connected iPhone, then build, install and open the app.

use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const BUNDLE_ID: &str = "com.lucaswilliameufrasio.satchel";
const GOOGLE_SUFFIX: &str = ".apps.googleusercontent.com";
/// Xcode reads this file through `XCODE_XCCONFIG_FILE`; it stays outside the checkout.
const XCCONFIG: &str = "ios.xcconfig";

const GOOGLE_STEPS: &str = "
Como criar o CLIENT_ID do iPhone (os nomes na tela podem variar com o idioma):

  1. Escolha o projeto do Satchel no topo da página, o mesmo do cliente do computador.
     Se ainda não existe, crie: https://console.cloud.google.com/projectcreate
  2. Ative a Google Drive API:
     https://console.cloud.google.com/apis/library/drive.googleapis.com
  3. Se o Google pedir, configure a tela de consentimento, com público Externo:
     https://console.cloud.google.com/auth/overview
  4. Em Público-alvo, adicione como usuário de teste a conta Google que vai guardar os arquivos:
     https://console.cloud.google.com/auth/audience
  5. Crie o cliente:
     https://console.cloud.google.com/auth/clients/create
       Tipo de aplicativo: iOS
       Nome: Satchel iPhone
       ID do pacote (bundle ID): com.lucaswilliameufrasio.satchel
       ID da App Store e ID da equipe: deixe em branco
  6. Copie o ID do cliente, que termina em .apps.googleusercontent.com, e cole aqui.

O cliente do computador é outro, do tipo Aplicativo para computador. O dele não serve aqui.
";

#[derive(Debug, PartialEq)]
struct Phone {
    /// The id `devicectl` takes.
    identifier: String,
    /// The hardware id `xcodebuild` takes.
    udid: String,
    label: String,
}

pub fn run(config_dir: &Path) -> Result<(), String> {
    let config = google_config(config_dir)?;
    let phone = choose(list_phones()?)?;
    println!("Compilando para {}. A primeira vez demora.", phone.label);

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let derived = root.join("target/ios");
    step(Command::new("rustup").args(["target", "add", "aarch64-apple-ios"]))?;
    let mut build = Command::new("xcodebuild");
    build
        .current_dir(&root)
        // `cargo run` points this at Rust libraries; Xcode must not see it.
        .env_remove("DYLD_FALLBACK_LIBRARY_PATH")
        .args(["-quiet", "-project", "ios/Satchel.xcodeproj"])
        .args(["-scheme", "Satchel", "-configuration", "Debug"])
        .arg("-destination")
        .arg(format!("platform=iOS,id={}", phone.udid))
        .arg("-derivedDataPath")
        .arg(&derived)
        .args([
            "-allowProvisioningUpdates",
            "-allowProvisioningDeviceRegistration",
            "build",
        ]);
    if let Some(config) = config {
        build.env("XCODE_XCCONFIG_FILE", config);
    }
    step(&mut build)?;

    let app = derived.join("Build/Products/Debug-iphoneos/Satchel.app");
    let device = ["--device", phone.identifier.as_str()];
    step(
        Command::new("xcrun")
            .args(["devicectl", "device", "install", "app"])
            .args(device)
            .arg(app),
    )?;
    println!("Instalado em {}.", phone.label);
    let opened = step(
        Command::new("xcrun")
            .args(["devicectl", "device", "process", "launch"])
            .args(device)
            .arg(BUNDLE_ID),
    );
    if opened.is_err() {
        println!(
            "O app foi instalado, mas não abriu. Desbloqueie o iPhone e, se ele pedir, confie no \
             desenvolvedor em Ajustes → Geral → VPN e Gerenciamento de Dispositivo. Depois toque no Satchel."
        );
    }
    Ok(())
}

/// The saved Google client, or one typed now. `None` builds without Google Drive.
fn google_config(config_dir: &Path) -> Result<Option<PathBuf>, String> {
    let path = config_dir.join(XCCONFIG);
    if path.is_file() {
        println!("Usando o cliente do Google em {}.", path.display());
        return Ok(Some(path));
    }
    println!(
        "Cole o CLIENT_ID do cliente OAuth do tipo iOS (bundle ID {BUNDLE_ID}).\n\
         Crie em https://console.cloud.google.com/auth/clients\n\
         Digite ? para ver o passo a passo. Enter vazio continua sem Google Drive."
    );
    let text = loop {
        let answer = ask("CLIENT_ID: ")?;
        match answer.as_str() {
            "" => return Ok(None),
            "?" => println!("{GOOGLE_STEPS}"),
            id => match xcconfig(id) {
                Some(text) => break text,
                None => println!(
                    "O CLIENT_ID precisa terminar em {GOOGLE_SUFFIX}. Copie de novo ou digite ?."
                ),
            },
        }
    };
    fs::create_dir_all(config_dir)
        .and_then(|()| fs::write(&path, text))
        .map_err(|err| format!("Não foi possível salvar {}: {err}", path.display()))?;
    println!("Salvo em {}. Apague o arquivo para trocar.", path.display());
    Ok(Some(path))
}

fn xcconfig(id: &str) -> Option<String> {
    let name = id.strip_suffix(GOOGLE_SUFFIX)?;
    let valid = |c: char| c.is_ascii_alphanumeric() || c == '-';
    if name.is_empty() || !name.chars().all(valid) {
        return None;
    }
    Some(format!(
        "SATCHEL_GOOGLE_IOS_CLIENT_ID = {id}\n\
         SATCHEL_GOOGLE_IOS_REVERSED_CLIENT_ID = com.googleusercontent.apps.{name}\n"
    ))
}

fn list_phones() -> Result<Vec<Phone>, String> {
    let file = std::env::temp_dir().join(format!("satchel-devices-{}.json", std::process::id()));
    let output = Command::new("xcrun")
        .args(["devicectl", "list", "devices", "--json-output"])
        .arg(&file)
        .output()
        .map_err(|_| "Rode num Mac com o Xcode instalado.".to_string())?;
    let json = fs::read(&file);
    let _ = fs::remove_file(&file);
    if !output.status.success() {
        return Err(format!(
            "O Xcode não conseguiu listar os aparelhos:\n{}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let json = json.map_err(|err| format!("Não foi possível ler a lista de aparelhos: {err}"))?;
    parse_phones(&json).ok_or_else(|| "Lista de aparelhos do Xcode em formato inesperado.".into())
}

fn parse_phones(json: &[u8]) -> Option<Vec<Phone>> {
    let root: serde_json::Value = serde_json::from_slice(json).ok()?;
    let devices = root.pointer("/result/devices")?.as_array()?;
    let mut phones = Vec::new();
    for device in devices {
        let text = |path: &str| device.pointer(path).and_then(|value| value.as_str());
        if text("/hardwareProperties/platform") != Some("iOS")
            || text("/connectionProperties/pairingState") != Some("paired")
        {
            continue;
        }
        let (Some(identifier), Some(udid)) =
            (text("/identifier"), text("/hardwareProperties/udid"))
        else {
            continue;
        };
        let name = text("/deviceProperties/name").unwrap_or("iPhone");
        let model = text("/hardwareProperties/marketingName").unwrap_or("modelo desconhecido");
        let away = match text("/connectionProperties/tunnelState") {
            Some("unavailable") => ", fora de alcance",
            _ => "",
        };
        phones.push(Phone {
            identifier: identifier.into(),
            udid: udid.into(),
            label: format!("{name} ({model}{away})"),
        });
    }
    Some(phones)
}

fn choose(mut phones: Vec<Phone>) -> Result<Phone, String> {
    if phones.is_empty() {
        return Err(
            "Nenhum iPhone pareado. Conecte pelo cabo, desbloqueie, toque em Confiar e ligue o \
             Modo de Desenvolvedor em Ajustes → Privacidade e Segurança."
                .into(),
        );
    }
    println!("Escolha o aparelho:");
    for (index, phone) in phones.iter().enumerate() {
        println!("  {}. {}", index + 1, phone.label);
    }
    let answer = ask("Número [1]: ")?;
    let index = picked(&answer, phones.len()).ok_or("Esse número não está na lista.")?;
    Ok(phones.swap_remove(index))
}

fn picked(answer: &str, count: usize) -> Option<usize> {
    if answer.is_empty() {
        return Some(0);
    }
    let number: usize = answer.parse().ok()?;
    (1..=count).contains(&number).then(|| number - 1)
}

fn ask(prompt: &str) -> Result<String, String> {
    print!("{prompt}");
    let mut line = String::new();
    let read = io::stdout()
        .flush()
        .and_then(|()| io::stdin().lock().read_line(&mut line))
        .map_err(|err| format!("Não foi possível ler a resposta: {err}"))?;
    if read == 0 {
        return Err("Cancelado.".into());
    }
    Ok(line.trim().to_string())
}

fn step(command: &mut Command) -> Result<(), String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let status = command
        .status()
        .map_err(|err| format!("Não foi possível executar `{name}`: {err}"))?;
    if !status.success() {
        return Err(format!(
            "`{name}` falhou ({status}). Veja a mensagem acima."
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paired_ios_devices_are_offered() {
        let json = br#"{"result":{"devices":[
            {"identifier":"A","connectionProperties":{"pairingState":"paired","tunnelState":"disconnected"},
             "deviceProperties":{"name":"Meu iPhone"},
             "hardwareProperties":{"platform":"iOS","udid":"U1","marketingName":"iPhone 13"}},
            {"identifier":"B","connectionProperties":{"pairingState":"paired"},
             "hardwareProperties":{"platform":"watchOS","udid":"U2"}},
            {"identifier":"C","connectionProperties":{"pairingState":"unpaired"},
             "hardwareProperties":{"platform":"iOS","udid":"U3"}}]}}"#;
        let phones = parse_phones(json).expect("devices");
        assert_eq!(
            phones,
            [Phone {
                identifier: "A".into(),
                udid: "U1".into(),
                label: "Meu iPhone (iPhone 13)".into(),
            }]
        );
        assert!(parse_phones(b"{}").is_none());
    }

    #[test]
    fn the_choice_must_be_in_the_list() {
        assert_eq!(picked("", 2), Some(0));
        assert_eq!(picked("2", 2), Some(1));
        for wrong in ["0", "3", "x"] {
            assert_eq!(picked(wrong, 2), None);
        }
    }

    #[test]
    fn the_steps_name_the_real_bundle_id() {
        assert!(GOOGLE_STEPS.contains(BUNDLE_ID));
        assert!(GOOGLE_STEPS.contains(GOOGLE_SUFFIX));
    }

    #[test]
    fn the_reversed_id_comes_from_the_client_id() {
        let text = xcconfig("123-abc.apps.googleusercontent.com").expect("valid");
        assert!(text.contains("CLIENT_ID = 123-abc.apps.googleusercontent.com\n"));
        assert!(text.contains("REVERSED_CLIENT_ID = com.googleusercontent.apps.123-abc\n"));
        assert!(xcconfig("123-abc").is_none());
        assert!(xcconfig("a\nB = c.apps.googleusercontent.com").is_none());
    }
}
