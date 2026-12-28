# Teste com a conta Google real (PC, Android e iPhone)

Roteiro curto para o Lucas. O objetivo é provar que os três aparelhos usam a mesma conta Google e que qualquer um deles recupera os arquivos com o primeiro aparelho desligado. Ninguém além de você faz o login e o cadastro no console. Não anote tokens, a frase nem o conteúdo de arquivos pessoais: use arquivos de teste.

O que este roteiro ainda não cobre: fotos e pastas de outros apps, retenção e assinatura para a loja.

## 0. Uma vez, no Google Cloud (você)

1. No projeto pessoal do Satchel, habilite a **Google Drive API**.
2. Na tela de consentimento, deixe em *Testing* e adicione a conta dos 5 TB como **usuário de teste**.
3. Crie três clientes OAuth **no mesmo projeto** (senão um aparelho não enxerga os arquivos do outro com `drive.file`):
   - **Aplicativo para computador**: baixe o JSON.
   - **Android**: pacote `io.github.lucaswilliameufrasio.satchel` e o SHA-1 do certificado que assina o APK que você vai instalar. Para a build de debug:
     `keytool -list -v -keystore ~/.android/debug.keystore -alias androiddebugkey -storepass android -keypass android | grep SHA1`
   - **iOS**: bundle ID `io.github.lucaswilliameufrasio.satchel`. Guarde `CLIENT_ID` e `REVERSED_CLIENT_ID`.

## 1. Preparar as três builds

- **PC (Linux)**, na raiz do repositório:
  ```sh
  cargo satchel doctor
  cargo satchel setup-drive "/caminho/do/cliente-desktop.json"
  ```
- **Android** (celular com depuração USB ligada):
  ```sh
  scripts/build-android-ffi.sh
  android/gradlew -p android -PsatchelGoogleDrive=true :app:installDebug
  ```
  Se o `gradlew` não existir, gere o wrapper como em [publicacao-mobile.md](publicacao-mobile.md).
- **iPhone**: num Mac com a sua equipe pessoal, crie o `.xcconfig` local com `DEVELOPMENT_TEAM`, `SATCHEL_GOOGLE_IOS_CLIENT_ID` e `SATCHEL_GOOGLE_IOS_REVERSED_CLIENT_ID`, como no passo 3.2 de [publicacao-mobile.md](publicacao-mobile.md), e rode o esquema `Satchel` no aparelho pelo Xcode. O iPhone físico ainda não foi validado; se a assinatura falhar, anote a mensagem.

## 2. PC: criar e guardar a frase

1. `cargo satchel run` → na bandeja, abra a configuração → **Conectar Google Drive**.
2. Escolha uma pasta de teste vazia (por exemplo `~/SatchelTeste`) e autorize a conta dos 5 TB no navegador.
3. Guarde as **24 palavras** no gerenciador de senhas e confirme na tela.
4. Coloque `teste-1.txt` com um texto que você reconheça. Espere o painel dizer que sincronizou.
5. No drive.google.com, confira que existe a pasta `Satchel` e que o conteúdo dela não é legível.

## 3. PC: histórico (o que entrou agora)

1. Edite `teste-1.txt` e espere sincronizar. Depois apague o arquivo e espere de novo. Deixe outro arquivo na pasta: uma pasta totalmente vazia é tratada como aparelho novo e recebe tudo de volta.
2. No painel, na pasta, abra **Versões antigas e arquivos apagados**. `teste-1.txt` deve aparecer em **Arquivos apagados**. Toque em **Trazer de volta para a pasta** e confira o conteúdo da última versão.
3. Abra `teste-1.txt` na lista de baixo, escolha a versão mais antiga e **Salvar uma cópia ao lado**. A cópia leva a data no nome, e o arquivo atual não muda.

## 4. Android com o PC desligado

1. **Desligue o PC** (desligar mesmo, não só fechar o app).
2. No Android, instalação nova → **Recuperar arquivos existentes → Google Drive** → a mesma conta.
3. Digite uma frase errada: deve ser recusada. Depois digite a frase certa: o catálogo abre com `teste-1.txt`.
4. **Baixar agora**, ligue o modo avião e abra **Disponíveis offline**: o arquivo abre com o mesmo conteúdo.
5. Desligue o modo avião. Se escolher uma pasta do celular para sincronizar, coloque nela `do-android.txt`.

## 5. iPhone com o PC e o Android desligados

1. Desligue o Android também.
2. No iPhone, repita o passo 4: **Recuperar arquivos existentes → Google Drive**, frase errada recusada, frase certa abre, **Baixar agora**, modo avião, **Disponíveis offline**.

## 6. Religar e conferir

1. Ligue o PC e abra o Satchel. Se você criou `do-android.txt` no passo 4, ele deve chegar à pasta de teste.
2. Em **Aparelhos**, os três devem aparecer. Para testar a revogação, remova o iPhone: depois disso ele não deve ler uma versão nova, mas a cópia já baixada continua nele.

## O que anotar em progresso.md

Para cada passo: o aparelho, o sistema, passou ou não e a mensagem de erro exata, se houver. Anote também quanto tempo a primeira sincronização levou e o tamanho aproximado da pasta. Não anote tokens, a frase nem o conteúdo dos arquivos.
