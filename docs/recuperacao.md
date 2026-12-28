# Recuperar arquivos com a frase do Satchel

Ao criar um repositório ou trocar a senha de recuperação, o Satchel mostra **24 palavras em inglês**. Guarde a frase inteira, na ordem, em um gerenciador de senhas ou numa cópia que continue acessível se perder os aparelhos. Guarde também a referência do armazenamento e como entrar nele. O acesso ao provedor e a frase são duas coisas diferentes: a conta abre o armazenamento; a frase abre o repositório cifrado.

## Conectar outro computador com Google Drive

1. Desligue o primeiro aparelho ou saia do Satchel nele. No novo computador, escolha **Conectar Google Drive** e autorize a mesma conta, em uma build que use o cadastro OAuth do mesmo projeto Satchel.
2. Quando o Satchel encontrar os arquivos existentes, digite a frase guardada. O app ignora maiúsculas, espaços repetidos e outros separadores de espaço entre palavras. Ele confere as 24 palavras e o checksum BIP‑39 antes de tentar abrir o repositório. Se o formato for recusado, confira a lista e a ordem; se uma frase válida não abrir os arquivos, confira se ela pertence àquela conta e àquele repositório.
3. Confirme a pasta local e confira que o arquivo de teste chega com o conteúdo esperado. A recuperação cria uma chave individual para o novo aparelho; ele não precisa guardar a frase nem pedir aprovação ao primeiro. Em Android e iPhone, o caminho de entrada existente é **Recuperar arquivos existentes → Google Drive**.

O convite por QR/código continua disponível nos armazenamentos que já o suportam e não contém a frase. No desktop, a entrada direta descrita acima é do Google Drive; para outros armazenamentos, use o fluxo disponível ou restaure pelo restic. Repositórios do Satchel com a senha anterior em hexadecimal continuam aceitando os 64 dígitos, mesmo com espaços entre os grupos no Satchel. Repositórios muito antigos, criados antes de existir uma chave identificada como recuperação, ainda podem ser abertos pelo restic; para autorizar outro aparelho pelo Satchel nesses casos, use **Trocar senha de recuperação** em um administrador já configurado. Não é preciso migrar o formato do repositório.

## Versões antigas e arquivos apagados

Apagar um arquivo num aparelho tira ele dos outros, mas o Satchel não apaga snapshots: a versão anterior continua no repositório. No desktop, no painel, cada pasta tem **Versões antigas e arquivos apagados**:

- **Arquivos apagados** lista o que nenhum aparelho mantém mais, com a data e o tamanho da última versão. **Trazer de volta para a pasta** grava essa versão onde o arquivo estava e sincroniza na hora. Se essa sincronização falhar, o arquivo fica na pasta e vai na próxima.
- **Arquivos na pasta** abre as versões de um arquivo, da mais nova para a mais antiga. **Salvar uma cópia ao lado** grava a versão escolhida com a data no nome, como `plano (2026-12-20 14.03).txt`. O arquivo atual não é tocado, e uma segunda cópia ganha um número em vez de sobrescrever a primeira.

Nos celulares essa tela ainda não existe: restaure pelo desktop ou pelo restic. Nada disso apaga histórico. A proposta de retenção está em [retencao.md](retencao.md).

## Restaurar com o restic oficial

Passe o endereço do repositório e digite a senha no prompt do restic. Para uma frase nova, digite **as 24 palavras em minúsculas e na ordem salva, separadas por um único espaço**, sem aspas. Para um repositório antigo, digite a senha **hexadecimal em minúsculas, sem espaços**. O restic usa a senha literalmente; a normalização acima é do Satchel.

```sh
restic -r /caminho/do/repositorio snapshots
restic -r /caminho/do/repositorio restore ID_DO_SNAPSHOT --target /caminho/da/restauracao
```

Use o ID exibido por `snapshots` e uma pasta de destino separada. Para um repositório no Drive, primeiro obtenha uma cópia completa da pasta cifrada ou configure um [backend rclone no restic](https://restic.readthedocs.io/en/stable/030_preparing_a_new_repo.html) que consiga **ver a pasta existente**. A frase não dá acesso ao Google Drive, e autorizar um aplicativo OAuth diferente com `drive.file` não torna automaticamente visíveis os arquivos criados pelo Satchel. Não coloque a frase em argumentos do terminal nem em scripts.

## O que é igual ao Atuin

O [guia do Atuin](https://docs.atuin.sh/cli/guide/sync/) orienta a guardar a chave mostrada por `atuin key` e fornecê-la ao entrar em outro aparelho. No [código da chave](https://github.com/atuinsh/atuin/blob/1c0ee691f91544d0debcaef1bf234ca9e5eb602d/crates/atuin-common/src/encryption/paseto_v4.rs#L395-L415) e no [login](https://github.com/atuinsh/atuin/blob/1c0ee691f91544d0debcaef1bf234ca9e5eb602d/crates/atuin/src/command/client/account/login.rs#L300-L320), a frase BIP‑39 representa os bytes de uma chave gerada pelo Atuin. O Satchel segue a mesma experiência de salvar e digitar palavras; a frase canônica é a senha que o restic já aceita. O Satchel continua usando a criptografia e o formato de repositório do restic. Fontes consultadas em 25/12/2026.
