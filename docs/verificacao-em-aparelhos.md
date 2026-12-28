# Verificação em aparelhos e contas reais

O que falta provar do plano e não cabe num simulador nem num emulador. Cada item diz o que fazer e o que anotar em [progresso.md](progresso.md).

**Evidência local (30/11/2026).** No Android API 35, os dez testes instrumentados passaram, incluindo a leitura de `notes/from-desktop.txt` publicado pelo desktop em Floci e a leitura de `a.txt` na cópia local depois de tornar o repositório indisponível. No simulador iOS, passaram 13 testes de produto/unidade e 11 de interface com Floci; o teste da pasta também abriu `hello.txt` pela lista offline. No desktop, o teste de aprovação recuperou a decisão do mesmo convite depois de reabrir o perfil com um novo servidor local. Esses testes não usaram uma conta Google. O teste no iPhone físico ficou bloqueado por falta de perfis de provisionamento do aplicativo e da extensão Arquivos.

## 1. Chave por aparelho cortada de verdade

Precisa de uma conta com um bucket versionado e uma chave de manutenção com permissão para criar chaves.

- **AWS S3:** a chave de manutenção com `iam:CreateUser`, `iam:PutUserPolicy`, `iam:CreateAccessKey`, `iam:ListAccessKeys`, `iam:DeleteAccessKey`, `iam:DeleteUserPolicy` e `iam:DeleteUser`.
- **B2:** a chave de manutenção com `writeKeys`.
- **R2:** um token da Cloudflare que cria tokens (Usuário → API Tokens → Edit), no campo opcional.

Passos:

1. No desktop, crie o repositório nesse bucket.
2. Adicione um segundo aparelho. A aprovação deve terminar com “Pronto” sem a frase da chave compartilhada.
3. No segundo aparelho, sincronize uma vez.
4. No desktop, abra Remover um aparelho. O aparelho deve aparecer com “Ele tem chave própria no bucket”. Remova.
5. No segundo aparelho, sincronize de novo. Deve falhar.
6. No console do provedor, confira que o usuário IAM, a chave de aplicação ou o token `satchel-…` sumiu.

Anote: provedor, se o passo 5 falhou e a mensagem que apareceu.

## 2. Leitor de tela

1. **iPhone (VoiceOver):** percorra primeira abertura, Entrar neste aparelho, Criar repositório, a senha de recuperação, o convite e a aprovação.
2. **Android (TalkBack):** o mesmo percurso.
3. Em cada tela, confira que o título é lido como cabeçalho, que cada botão diz o que faz e que a senha e o código são lidos em grupos.

Anote: aparelho, sistema e qualquer elemento lido errado ou pulado.

## 3. Câmera e QR

1. No desktop, abra Adicionar aparelho.
2. No celular, toque em **Conectar aos meus arquivos → Ler QR** e aponte para o convite.
3. Os campos devem ser preenchidos, e a aprovação no desktop deve mostrar o mesmo código dos dois lados.

Anote: aparelho, se leu na primeira tentativa e quanto tempo levou.

## 4. Usar a cota do Google Drive e recuperar em outro aparelho

O roteiro curto, passo a passo, está em [teste-conta-google.md](teste-conta-google.md). O texto abaixo é o detalhe.

Use builds cadastradas no mesmo projeto Google Cloud, conforme o [README](../README.md). Para testar no desktop Linux, na raiz do repositório:

```sh
cargo satchel doctor
```

Se o `doctor` indicar que falta OAuth, habilite a Drive API no seu projeto pessoal, cadastre a conta dos 5 TB como testadora se o consentimento estiver em *Testing* e baixe o JSON do cliente OAuth **Aplicativo para computador**. Instale-o uma vez:

```sh
cargo satchel setup-drive "/caminho/do/arquivo-baixado.json"
```

Rode `cargo satchel run`, abra a configuração pela bandeja e escolha **Conectar Google Drive**. Selecione uma pasta de teste e, no navegador, autorize a conta dos 5 TB. Se o repositório for novo, confirme a criação e guarde a frase de 24 palavras. Se já existir, informe a frase ou senha hexadecimal existente. Veja o [guia de recuperação e restic](recuperacao.md).

Coloque um arquivo de conteúdo conhecido na pasta de teste. Confira no painel se a sincronização terminou e na conta Google se a pasta `Satchel` foi criada. O conteúdo legível deve continuar na pasta local; no Drive ficam as cópias cifradas.

Desligue o computador. Em uma instalação nova no celular, escolha **Recuperar arquivos existentes → Google Drive**. Tente uma senha incorreta: o catálogo não deve abrir. Use a mesma conta Google e a senha guardada; confira o conteúdo do arquivo. Escolha **Baixar agora**, desconecte a rede e abra **Disponíveis offline**. A cópia deve abrir no iOS ou permitir salvar os mesmos bytes no Android.

Volte à rede. Em um administrador, abra **Aparelhos** e remova a chave individual do celular. O aparelho removido não deve conseguir ler uma versão nova. A cópia já baixada continua disponível. Registre conta de teste, plataforma e resultado, sem incluir tokens, senhas ou o conteúdo do arquivo pessoal.
