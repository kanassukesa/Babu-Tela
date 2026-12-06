# Do clique num link ao navegador

Medido em 2/12/2026 neste PC (Windows 11, Windows PowerShell 5.1, Edge
como navegador padrão, já aberto). Cada link aponta para uma página servida
neste PC, e o tempo vai do clique até o Edge pedir essa página. A página
fecha a própria aba.

- **antes**: o app abria o link com o crate `open` 5.4.4, que inicia o
  Windows PowerShell (`powershell.exe -NoProfile -NonInteractive -Command`)
  e só então chama `Start-Process`.
- **depois**: o app chama `ShellExecuteEx` direto, numa thread com COM num
  apartamento de uma thread só e sem DDE.

## No app

O passo `abrir-link:<endereço>` do modo de teste abre o link como um clique
numa mensagem e anota o momento. Cada série teve quatro execuções do app,
na ordem antes, depois, depois, antes.

| Série | Antes (ms) | Depois (ms) |
| --- | --- | --- |
| 1: 3 links, 2 s depois de abrir | 342 · 914 · 589 · 4280 · 283 · 536 | 2944 · 33 · 44 · 439 · 35 · 36 |
| 2: 4 links, 10 s depois de abrir | 3057 · 3488 · 264 · 350 · 433 · 292 · 311 · 510 | 1382 · 31 · 33 · 59 · 38 · 31 · 34 · 85 |
| 3: 4 links, 10 s depois de abrir | 16943 · 9941 · 2941 · 1153 · 283 · 318 · 307 · 292 | 244 · 38 · 32 · 33 · 39 · 32 · 34 · 33 |
| Medianas | 562 · 391 · 736 | 40 · 36 · 33 |

Na série 3, a chamada ao Windows (`ShellExecuteEx`) levou 214 ms na
primeira vez de uma execução do app e de 3 a 7 ms nas outras. Nessa série,
o servidor da página também anotou qual programa estava na frente.

Na primeira execução da série 3, com o PowerShell, o app estava na frente
e o Edge atrás. Os três primeiros links chegaram ao Edge no mesmo instante,
16,9 s depois do primeiro clique, quando a janela do Edge veio para a
frente. O Windows só deixa um programa vir para a frente se quem o iniciou
estiver na frente. Com o PowerShell no meio, quem inicia o Edge é o
PowerShell, que não está. Nas execuções do depois dessa série, o Edge já
estava na frente, então elas não mediram esse caso.

As demoras de 1,4 e 2,9 s do depois foram o primeiro link de uma execução,
nas séries 1 e 2, antes de o app medir a chamada ao Windows e anotar a
janela da frente.

## Fora do app

Um programa à parte (fora do repositório), do mesmo jeito que o app:

| Teste | Resultado |
| --- | --- |
| PowerShell como o `open` o inicia, 10 vezes, sem abrir nada | 264 a 284 ms, 418 ms na primeira |
| 4 links de cada jeito, intercalados | PowerShell 919 · 302 · 282 · 284 ms; ShellExecuteEx 45 · 37 · 179 · 36 ms |
| O primeiro `ShellExecuteEx` de um processo novo, 8 vezes | 11 a 13 ms na chamada (COM 2 a 3 ms); o Edge pediu a página de 62 a 499 ms depois |
