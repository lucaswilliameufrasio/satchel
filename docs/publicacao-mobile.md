# Publicar o Satchel no Google Play e na App Store

O [`release.toml`](../release.toml) usa `mobile-release` para gerar os artefatos assinados e indicar o destino de cada envio. Comece por **Play interno** e **TestFlight**; produção é uma etapa separada. Use contas e credenciais do projeto pessoal do Satchel. O iOS precisa de um **Mac pessoal** com Xcode e acesso à equipe Apple que vai publicar o app.

## 1. Instalar a CLI e preparar uma versão

Na raiz do repositório, com Go e Ruby 3.2 ou superior com Bundler:

```sh
go install github.com/lucaswilliameufrasio/mobile-release/v2/cmd/mobile-release@v2.5.0
mobile-release version
cargo satchel check
```

O primeiro comando deve instalar a versão `v2.5.0`; se `mobile-release` não aparecer, adicione o diretório de binários do Go ao `PATH`. Para publicar, use uma revisão já commitada e sem alterações rastreadas. Atualize `versionName` em `android/app/build.gradle.kts` e `MARKETING_VERSION` do app e da extensão no Xcode ao preparar uma nova versão pública. A CLI gera o número de build a partir do minuto em UTC: para reenviar com um novo número, espere virar o minuto e confira se ficou acima do último aceito pela loja.

Os comandos `-dry-run` abaixo isolam o cache do Fastlane. Na v2.5.0, um plano pode marcar o cache como instalado sem instalar as gems. Use o prefixo `env` só no plano; no envio, rode `mobile-release` no ambiente normal. O plano pode mostrar credenciais ausentes; para conferir as credenciais reais, use `doctor`.

### Google Drive na versão distribuída

Cadastre os clientes desktop, Android e iOS no **mesmo projeto Google Cloud pessoal**, com a Drive API habilitada. Para uma versão pública, o consentimento deve permitir que os usuários da loja entrem; não deixe o projeto OAuth em *Testing* com uma lista fechada. Se o Google Cloud exigir verificação, conclua-a antes de abrir a versão ao público.

- **Android:** o cliente OAuth usa `io.github.lucaswilliameufrasio.satchel` e o **SHA-1 do certificado de assinatura do app** em **Play Console → Integridade do app**. O certificado de upload serve para enviar o AAB, mas não assina o APK entregue pelo Play. Para um APK local, cadastre também o certificado que assina aquele APK. O `release.toml` já habilita Google Drive nas builds Android.
- **iOS:** use o cliente iOS do bundle ID `io.github.lucaswilliameufrasio.satchel` e guarde o `CLIENT_ID` e o `REVERSED_CLIENT_ID` para a configuração do Xcode abaixo.

## 2. Google Play: AAB assinado e teste interno

**Bloqueio para enviar à loja:** o Satchel ainda compila e mira a API 35. Desde 31/08/2026, o [Google Play exige API 36](https://support.google.com/googleplay/android-developer/answer/11926878) para novos apps e atualizações de celular. É possível gerar um AAB local com a árvore atual. Antes de enviar uma versão para revisão, migre `compileSdk` e `targetSdk` para 36, use uma versão compatível do Android Gradle Plugin e valide o app no Android 16.

1. Para a build local da árvore atual, instale JDK, Gradle 8.14 e o Android SDK, incluindo `platforms;android-35`, `platform-tools` e `ndk;28.2.13676358`. Use as versões do projeto atualizado quando a migração estiver pronta.

   Em Bash, ajuste o exemplo de `ANDROID_HOME` se o SDK estiver em outro lugar. Gere o wrapper local que o `mobile-release` chama no Android:

   ```bash
   export ANDROID_HOME="$HOME/Android/Sdk"
   rustup target add aarch64-linux-android x86_64-linux-android
   gradle -p android wrapper --gradle-version 8.14 --distribution-type all
   android/gradlew -p android --version
   ```

   Confira `Gradle 8.14`. O wrapper local é ignorado pelo Git. Durante a build, a CLI executa `scripts/build-android-ffi.sh` para incluir `libsatchel_ffi.so` em `arm64-v8a` e `x86_64`.

2. Crie o Satchel no [Play Console](https://play.google.com/console) e configure o Play App Signing. Se ainda não houver AAB aceito para esse app, gere o primeiro pacote assinado localmente:

   ```sh
   mobile-release deploy -env play-bootstrap -platform android -dry-run
   mobile-release deploy -env play-bootstrap -platform android
   ```

   Confira `environment: play-bootstrap`, `destinations: artifacts` e `platforms: android`. Se a CLI oferecer configurar as credenciais, aceite e informe o arquivo da **chave de upload**, o alias e as senhas no terminal. Confirme a build local se o resumo estiver correto; se mostrar outro destino, cancele com `Ctrl+C`. Pegue o `.aab` em `dist/play-bootstrap/android/` e envie manualmente pela tela **Teste interno → Criar nova versão** no Play Console. Depois que o Play App Signing disponibilizar o SHA-1, registre-o no Google Cloud antes de testar login pelo app instalado da loja.

3. Para os envios seguintes, habilite a Google Play Android Developer API e conceda acesso ao Satchel, no Play Console, à conta de serviço usada pela automação. Use `setup` para apontar para o JSON da conta de serviço e fornecer a assinatura de upload se a CLI ainda pedir:

   ```sh
   mobile-release setup -env play-internal
   mobile-release doctor -env play-internal
   env XDG_CACHE_HOME="$(mktemp -d "${TMPDIR:-/tmp}/satchel-release.XXXXXX")" \
     mobile-release deploy -env play-internal -platform android -dry-run </dev/null
   mobile-release deploy -env play-internal -platform android
   ```

   O plano deve mostrar `environment: play-internal`, `destinations: play` e `Google Play (internal)`. Na confirmação, digite `play-internal` se for esse o destino; caso contrário, cancele. O `.aab` fica em `dist/play-internal/android/`. Adicione os testadores e use o link de adesão no Play Console para instalar o APK assinado pelo Play. O envio pela CLI não substitui os requisitos de teste fechado que o Play Console possa exigir da conta.

## 3. iOS: archive assinado e TestFlight

1. No [Apple Developer](https://developer.apple.com/account/), na equipe pessoal de publicação, registre os App IDs `io.github.lucaswilliameufrasio.satchel` e `io.github.lucaswilliameufrasio.satchel.files`. Associe **os dois** ao App Group `group.io.github.lucaswilliameufrasio.satchel`. O app e a extensão Arquivos também compartilham o grupo de chaveiro declarado nos arquivos `.entitlements`. No [App Store Connect](https://appstoreconnect.apple.com/), crie o app usando o identificador principal e gere uma chave de API com as permissões necessárias para upload e provisionamento. Guarde o `.p8`, o Key ID e o Issuer ID para o `setup`.

2. Em Bash, no Mac pessoal, prepare os alvos Rust e crie um `.xcconfig` local fora do checkout. No exemplo, substitua os três valores pelo **Team ID pessoal** e pelos identificadores do cliente iOS:

   ```bash
   rustup target add aarch64-apple-ios aarch64-apple-ios-sim
   mkdir -p "$HOME/.config/satchel"
   cat > "$HOME/.config/satchel/release-ios.xcconfig" <<'EOF'
   DEVELOPMENT_TEAM = SEU_TEAM_ID
   SATCHEL_GOOGLE_IOS_CLIENT_ID = SEU_CLIENT_ID
   SATCHEL_GOOGLE_IOS_REVERSED_CLIENT_ID = SEU_REVERSED_CLIENT_ID
   EOF
   export XCODE_XCCONFIG_FILE="$HOME/.config/satchel/release-ios.xcconfig"
   export MOBILE_RELEASE_IOS_TEAM_ID=SEU_TEAM_ID
   xcodebuild -project ios/Satchel.xcodeproj -scheme Satchel \
     -configuration Release -destination 'generic/platform=iOS' -showBuildSettings \
     | grep -E 'DEVELOPMENT_TEAM =|SATCHEL_GOOGLE_IOS_.* ='
   xcodebuild -project ios/Satchel.xcodeproj -target SatchelFiles \
     -configuration Release -sdk iphoneos -showBuildSettings \
     | grep 'DEVELOPMENT_TEAM ='
   ```

   Se `release-ios.xcconfig` já existir, edite-o em vez de executar o `cat` de novo. Antes de prosseguir, confira que o **app e a extensão** mostram o mesmo Team ID pessoal e que os valores OAuth não são os marcadores do exemplo. Se aparecer outra equipe, pare: o projeto Xcode tem configurações de equipe próprias, e o arquivo local deve sobrescrevê-las. Não use uma sessão Apple de empresa. A build Xcode compila o Rust para `aarch64-apple-ios` durante o archive; `cargo` precisa estar no `PATH` dessa sessão.

3. No mesmo terminal, configure a chave da API e envie ao TestFlight:

   ```sh
   mobile-release setup -env testflight
   mobile-release doctor -env testflight
   env HOME="$(mktemp -d "${TMPDIR:-/tmp}/satchel-release.XXXXXX")" \
     mobile-release deploy -env testflight -platform ios -dry-run </dev/null
   mobile-release deploy -env testflight -platform ios
   ```

   No `setup`, informe o `.p8`, o Key ID e o Issuer ID quando pedidos. O plano deve mostrar `environment: testflight`, `destinations: testflight` e um archive `app-store`. Na confirmação, digite `testflight`; se o destino estiver diferente, cancele. A IPA fica em `dist/testflight/ios/app-store/app.ipa`. **Processing** no App Store Connect é esperado depois de aceitar o upload. Quando a build estiver disponível, adicione-a ao grupo interno e instale pelo TestFlight.

## 4. Validar e enviar para revisão

1. Nas builds instaladas do Play e do TestFlight, use uma conta Google real para executar [o roteiro de sincronização, recuperação e revogação](verificacao-em-aparelhos.md#4-usar-a-cota-do-google-drive-e-recuperar-em-outro-aparelho). No iOS, confira também se o Satchel aparece em **Arquivos**. Guarde plataforma, versão da build e resultado.
2. Preencha ficha da loja, imagens, política de privacidade e formulários de dados no Play Console e no App Store Connect. Responda às perguntas sobre criptografia na Apple conforme o que o Satchel usa. A CLI envia builds; ela não prepara as fichas, as capturas ou as respostas de privacidade.
3. **Play:** de preferência, promova no Play Console o AAB que passou no teste. Se precisar enviar uma nova build, configure `mobile-release setup -env play-production` e rode:

   ```sh
   env XDG_CACHE_HOME="$(mktemp -d "${TMPDIR:-/tmp}/satchel-release.XXXXXX")" \
     mobile-release deploy -env play-production -platform android -dry-run </dev/null
   mobile-release deploy -env play-production -platform android
   ```

   Confirme `play-production` só se o plano mostrar `Google Play (production)`. Esse ambiente envia como **rascunho**; abra o Play Console, revise a versão e envie-a para revisão.
4. **App Store:** de preferência, selecione a build que passou no TestFlight no App Store Connect e envie-a para revisão. Se precisar arquivar e enviar uma nova build pela CLI, preencha primeiro os dados e imagens da versão, configure `mobile-release setup -env app-store` e rode no Mac pessoal, com o mesmo `.xcconfig`:

   ```sh
   env HOME="$(mktemp -d "${TMPDIR:-/tmp}/satchel-release.XXXXXX")" \
     mobile-release deploy -env app-store -platform ios -dry-run </dev/null
   mobile-release deploy -env app-store -platform ios
   ```

   Confirme `app-store` só se o plano disser **App Store review submission**. A IPA fica em `dist/app-store/ios/app-store/app.ipa`; a CLI envia para revisão com liberação automática desligada.

**Como saber que terminou:** antes da publicação, a versão aprovada para testes deve aparecer no canal correto e instalar pelo link da loja. Para produção, confira o estado da revisão em cada console e, após aprovação e liberação, abra a ficha pública e instale a versão publicada. Um `-dry-run` termina com `Dry run finished; nothing was built or published.`
