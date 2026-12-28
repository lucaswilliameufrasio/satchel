# Retenção do histórico: proposta

**Situação: proposta, não implementada.** Nada no Satchel apaga snapshots hoje. Esta página descreve o que existe e o que proponho. A decisão é do Lucas.

## Como está hoje

- Toda sincronização que muda algo grava um snapshot daquele aparelho. A rodada que só recebe a versão de outro aparelho não grava; veja o bug conhecido em [progresso.md](progresso.md#histórico-e-restauração-2026-12-25).
- Nenhum código chama `forget` nem `prune`. O histórico cresce para sempre. A deduplicação do restic faz um arquivo que não mudou custar quase nada; o que cresce são os trechos alterados de cada versão.
- Por isso, um arquivo apagado ou uma versão antiga sempre volta, pela página de histórico do desktop ou pelo `restic` oficial.
- Com 5 TB no Google Drive, crescer sem limite não é um problema próximo para documentos. Pode virar um com fotos e vídeos que mudam com frequência.

## Proposta

1. **Regra por aparelho e por pasta**, no formato do `restic forget`, agrupada por aparelho (`host`) e pasta:
   - guardar **todos** os snapshots dos últimos **30 dias**;
   - depois, **1 por dia** até **90 dias**, **1 por semana** até **1 ano** e **1 por mês** até **3 anos**.
   - Na prática: qualquer versão volta por 30 dias, e um arquivo apagado continua recuperável por até 3 anos na versão mensal mais próxima.
2. **Nunca apagar**, independentemente da regra:
   - o snapshot mais novo de cada aparelho e pasta, que é o cursor da sincronização;
   - snapshots citados por um **Baixar agora** (`once`) ou por uma **marca de conflito** (`conflicts.snapshot_id`) que ainda esteja publicada.
3. **Só um aparelho principal executa.** Principal é quem criou o repositório ou virou principal com a frase, inclusive um celular. Os membros não recebem a credencial de manutenção. No Drive, qualquer aparelho tem o token, então a restrição é uma regra do app por papel, não uma falta de permissão.
4. **Primeiro manual, com prévia.** Um botão **Limpar histórico antigo…** no desktop mostra quantos snapshots saem, quanto espaço deve liberar e o que deixa de ser recuperável, e pede confirmação. A limpeza automática (mensal) só entra depois de algumas execuções manuais conferidas.
5. **Prune com trava exclusiva e numa janela calma.** O `prune` apaga packs e precisa da trava exclusiva do repositório. Um celular que sincroniza nesse momento recebe erro de trava e tenta de novo na rodada seguinte.

## Limites a decidir antes

- **S3 e B2 não liberam espaço com prune.** O setup exige versionamento ligado e recusa regra de ciclo de vida que apague objeto. Um pack apagado vira versão antiga do objeto e continua cobrado. Ou a retenção fica restrita a Drive e pasta, ou o setup passa a aceitar uma regra que expire versões antigas depois de N dias. Essa segunda opção enfraquece a proteção contra um aparelho que apague tudo.
- **Drive: lixeira ou exclusão definitiva.** Falta conferir se o backend do Drive no `rustic` manda o pack para a lixeira (aí o espaço só volta depois de 30 dias) ou apaga direto.
- **Os números.** 30 dias, 90 dias, 1 ano e 3 anos são um ponto de partida para backup pessoal. Diga se prefere outros.

## O que eu implementaria depois da aprovação

`forget` e `prune` do `rustic_core` no núcleo, com a regra e as exceções acima. Os testes provariam três coisas: o cursor, o `once` e o conflito sobrevivem; um arquivo apagado continua recuperável dentro da janela; e o `restic` oficial lê o repositório depois da limpeza. No desktop, a tela de prévia e confirmação.
