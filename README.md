# satchel

Sincronização cifrada e versionada de arquivos e pastas no storage da própria pessoa. O formato do repositório é o do [restic](https://restic.net/), para que a recuperação também funcione com o cliente oficial.

Não há servidor obrigatório. Cada aparelho fala com o storage. O pareamento entre aparelhos só entrega a configuração.

## Google Drive

Numa build com Google Drive habilitado, escolha **Conectar Google Drive**, selecione a pasta deste computador e autorize sua conta Google. Guarde a senha de recuperação. Para reconectar em outro computador, use a mesma conta e a senha guardada. As cópias em `Satchel` no Drive estão cifradas; os documentos legíveis ficam na pasta local. O Satchel usa o espaço disponível nessa conta, inclusive a cota compartilhada do plano Google One. O app solicita `drive.file` e guarda o token de renovação no chaveiro do sistema.

## Desenvolver e validar o desktop

Na raiz do repositório, rode `cargo satchel --help`. A ferramenta guia a configuração, sem `.env`:

| Comando | O que faz |
| --- | --- |
| `cargo satchel doctor` | Verifica o cliente OAuth e mostra como criá-lo no Google Cloud se estiver faltando. Não valida o login. |
| `cargo satchel setup-drive /caminho/do/arquivo.json` | Instala o JSON do cliente OAuth **Aplicativo para computador** no diretório local de configuração. Só precisa rodar uma vez. |
| `cargo satchel run` | Abre o app local. Na bandeja, entre em configuração e escolha **Conectar Google Drive**. |
| `cargo satchel check` | Roda formatação, Clippy e testes Rust. Consulte os pré-requisitos em [TESTING_STANDARD.md](TESTING_STANDARD.md). |
| `cargo satchel build` | Gera localmente o binário release com o cliente OAuth configurado. Não publica. |

Ao preparar uma distribuição, use o cliente OAuth do projeto que será mantido para o Satchel. Em modo *Testing*, só os usuários de teste autorizados no Google Cloud conseguem entrar. A build distribuída leva o cadastro OAuth do aplicativo; quem a instala só precisa autorizar a própria conta. `SATCHEL_GOOGLE_CLIENT_ID` e `SATCHEL_GOOGLE_CLIENT_SECRET` continuam disponíveis para builds automatizadas.

**Google Drive no celular:** cadastre os clientes Android, iOS e desktop **no mesmo projeto Google Cloud** para que `drive.file` dê acesso aos arquivos do mesmo aplicativo.

- **Android:** registre o pacote `io.github.lucaswilliameufrasio.satchel` com o SHA-1 do certificado que assina o APK instalado (por exemplo, o certificado do Play App Signing para distribuição). Compile com `-PsatchelGoogleDrive=true`. O consentimento é dado pelo Google Play Services; o aplicativo não precisa de um segredo OAuth.
- **iOS:** registre o bundle ID `io.github.lucaswilliameufrasio.satchel` como cliente iOS. Na configuração de build do Xcode, defina `SATCHEL_GOOGLE_IOS_CLIENT_ID` e `SATCHEL_GOOGLE_IOS_REVERSED_CLIENT_ID` com `CLIENT_ID` e `REVERSED_CLIENT_ID` do registro. O navegador retorna ao aplicativo pelo esquema registrado.
- No primeiro celular escolha **Começar a sincronizar → Google Drive**. Se as cópias já existem, escolha **Recuperar arquivos existentes → Google Drive**, entre na mesma conta e informe a senha de recuperação. A reconexão gera uma chave individual, sem precisar manter o primeiro aparelho ligado. Em **Disponíveis offline** ficam as cópias que já foram baixadas.

Para testar com uma conta real, siga o [roteiro de verificação em aparelhos](docs/verificacao-em-aparelhos.md#4-usar-a-cota-do-google-drive-e-recuperar-em-outro-aparelho). Para gerar e publicar builds Android e iOS com `mobile-release`, siga o [guia de publicação](docs/publicacao-mobile.md).

Em repositórios criados antes da distinção entre chave de aparelho e chave de recuperação, ambas tinham o mesmo formato. Para habilitar a autorização de outro administrador, use **Alterar senha de recuperação** em um aparelho administrador já configurado e guarde a nova senha. Os arquivos e as chaves dos aparelhos pareados continuam válidos.

O plano e o andamento estão em [`docs/plano.md`](docs/plano.md) e [`docs/progresso.md`](docs/progresso.md).

O núcleo está em `crates/satchel-core`. O pareamento está em `crates/satchel-pair`. A bandeja está em `crates/satchel-desktop`. O catálogo Android está em `android/`, e a ponte com o núcleo está em `crates/satchel-ffi`. As verificações estão em [`TESTING_STANDARD.md`](TESTING_STANDARD.md).
