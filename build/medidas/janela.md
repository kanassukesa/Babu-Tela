# Janela minimizada, restaurada e na bandeja

Medido em 2/12/2026 com `cargo xtask medir janela`, `janela-video` e
`janela-bandeja`: uma cópia do app (perfil `medir`) maximizada numa tela de
1920×1080, num PC com 16 núcleos lógicos, contra o servidor de teste na
Cloudflare. O processador está em % de um núcleo. O Gerenciador de Tarefas
mostra a fração do processador inteiro, 16 vezes menor neste PC.

**Restaurar** é o processador gasto nos 3 s depois de restaurar, além do
repouso para onde o app volta. **Segundo mais cheio** é o maior uso num
intervalo de 1 s em volta da restauração, a mesma janela de tempo do
Gerenciador de Tarefas. **Privada** é a memória privada no fim de cada
ciclo. **Na RAM** é o working set antes de minimizar e com a janela
minimizada.

- **antes**: até o commit da 0.14.3.
- **depois**: com um vídeo tocando, o player guarda só a imagem mais nova
  enquanto a janela está minimizada e a envia à placa no próximo quadro
  pintado.

## Canal de texto: 20 ciclos de 5 s minimizada e 5 s restaurada

| Versão | Restaurar | Segundo mais cheio | Minimizar | Repouso visível e minimizada | Privada no 1º e no último ciclo | Handles, GDI e USER no fim | Na RAM |
| --- | --- | --- | --- | --- | --- | --- | --- |
| antes | 5 ms (4 a 66) | 0,8 % | 2 ms | 0,23 % e 0,22 % | 173,1 e 172,9 MB | 866, 19 e 23 | 141 e 141 MB |
| depois | 6 ms (5 a 15) | 0,8 % | 2 ms | 0,21 % e 0,21 % | 172,9 e 172,8 MB | 869, 19 e 23 | 143 e 143 MB |

A memória privada variou menos de 0,01 MB por ciclo, e os handles e os
objetos GDI e USER não cresceram. O Windows não tirou nada da RAM ao
minimizar, então a restauração não teve faltas de página. Aqui a
restauração vem de outro processo e a janela não recebe o teclado.

## Vídeo 720p tocando com a janela minimizada: 5 ciclos

O vídeo de teste dura 12 s. Ele começa 1,5 s antes de cada minimização e
termina antes da restauração. A janela fica 12 s minimizada e 6 s
restaurada.

| Versão | Rodada | Restaurar | Segundo mais cheio | Na RAM antes e minimizada |
| --- | --- | --- | --- | --- |
| antes | 3 | 62 ms (60 a 64) | 6,7 % | 219 e 538 MB |
| antes | 4 | 73 ms (56 a 82) | 8,2 % | 218 e 536 MB |
| depois | 3 | 7 ms (6 a 8) | 1,3 % | 225 e 223 MB |
| depois | 4 | 8 ms (4 a 11) | 1,5 % | 246 e 244 MB |

Antes, cada imagem decodificada ia para o egui, que guarda as mudanças de
textura até um quadro ser pintado. Com a janela minimizada nenhum quadro é
pintado, então elas se acumulavam a cerca de 30 MB/s, e cada uma prendia uma
imagem que o decodificador não podia reaproveitar. Na restauração, tudo ia
para a placa de uma vez.

Com a janela visível, o vídeo tocou igual (`cargo xtask medir midia`):

| Versão | Imagens mostradas em 10 s | Entre quadros | Processador |
| --- | --- | --- | --- |
| antes | 266 | 34 ms | 10,4 % |
| depois | 259 | 34 ms | 11,2 % |

## Bandeja: 10 ciclos de 5 s na bandeja e 5 s aberta (depois)

| Abrir | Segundo mais cheio | Privada no 1º e no último ciclo | Handles, GDI e USER no fim |
| --- | --- | --- | --- |
| 14 ms (11 a 85) | 1,8 % | 172,1 e 171,8 MB | 876, 22 e 28 |

O **Abrir** da bandeja traz a janela para a frente e dá a ela o teclado,
como um clique no ícone da barra de tarefas. Em 6 dos 10 ciclos, abrir
custou de 11 a 15 ms. Nos outros 4, custou de 56 a 85 ms, porque o app
pintou quadros seguidos, até 144 por segundo. Esses quadros não vieram de
nenhum evento que o modo de medição deixa chegar ao app, e ele esconde só
os do mouse. O PC estava em uso, então o mais provável é o mouse passando
sobre a janela: o egui redesenha a cada movimento.
