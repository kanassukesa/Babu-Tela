# Memória do app ocioso

Medido em 3/12/2026 com `cargo xtask medir ocioso`: uma cópia do app (perfil
`medir`) aberta num canal de texto, parada por 20 s, contra o servidor de
teste na Cloudflare, num PC com uma NVIDIA GeForce RTX 5050 (Direct3D 12).
**Na RAM, só dele** é o número da coluna "Memória" do Gerenciador de
Tarefas. **Privada** é a memória que o app reservou do Windows, esteja ou
não na RAM. Os números dos heaps vêm do próprio app (`winsys::memory_parts`),
no fim da medição.

- **antes**: a 0.14.4.
- **depois**: as fontes do Windows mapeadas em vez de copiadas, e o heap de
  descritores do Direct3D 12 com 65.536 lugares em vez de um milhão.

| Versão | Na RAM, só dele | Privada | Nos heaps | Fora dos heaps (write-combined) |
| --- | --- | --- | --- | --- |
| antes | 76 MB | 173 MB | 29 MB | 147 MB (86 MB) |
| depois | 58 MB | 127 MB | 12 MB | 103 MB (56 MB) |

O processador ficou em 0,2 % de um núcleo nas duas.

## O que saiu

- **As fontes.** O app lia Segoe UI, Segoe UI Semibold, Consolas, Segoe UI
  Symbol e Segoe UI Emoji (12,3 MB sozinha) para a própria memória: 17 MB,
  todos na RAM. Mapeadas, as páginas são do arquivo, que o Windows divide
  com os outros programas e só lê onde um glifo é desenhado.
- **O heap de descritores.** O wgpu reserva, ao criar o dispositivo, lugar
  para `max_non_sampler_bindings` descritores de uma vez, e o padrão é um
  milhão. Na NVIDIA cada um tem 32 bytes: 30,5 MB que o driver mantém na
  memória do app. O egui usa um por textura. Na cópia instalada da 0.14.4,
  as páginas dessa região estavam todas no working set.

## O que fica

Na cópia medida depois, a varredura das regiões mostrou:

- **O driver da NVIDIA**: uma região de 18 MB zerada e inteira na RAM, e
  uma de 30 MB write-combined com 10 MB na RAM.
- **Os heaps do app**: 12 MB alocados.
- **O bloco de envio de texturas do wgpu** (write-combined): 10 MB, 7 MB na
  RAM. Pelo código do gpu-allocator, ele pode crescer com o uso até 32 MB,
  porque o último bloco de cada tipo nunca é devolvido.
- **O resto**: regiões menores e páginas alteradas de DLLs.

Uma sondagem à parte confirmou o custo do driver. Abrir o adaptador e criar
o dispositivo, já com 65.536 descritores e sem textura nenhuma, deixou 76 MB
de memória privada em regiões de 4 MB ou mais, 38 MB deles write-combined.
Liberar o adaptador WARP (o software do Windows) não soltou nada.

## O tamanho do heap de descritores

O tamanho não pode acompanhar o uso. Um heap de descritores visível aos
shaders tem tamanho fixo, só um fica ligado por vez, e trocar de heap pode
fazer a placa esperar até ficar ociosa
([Microsoft](https://learn.microsoft.com/en-us/windows/win32/direct3d12/shader-visible-descriptor-heaps)).
O wgpu 30 cria o seu único heap junto com o dispositivo, e a proposta de
dimensioná-los por command buffer
([gfx-rs/wgpu#7680](https://github.com/gfx-rs/wgpu/issues/7680)) ainda não
foi implementada. Por isso quem guarda texturas é que se mantém dentro dele:

- **imagens** (avatares e anexos), que só saíam por tempo, ficam em no
  máximo metade do heap (32.768), indo primeiro as desenhadas há mais tempo;
- **figurinhas** têm um orçamento de pixels;
- **slides** saem até um minuto depois de deixarem de ser desenhados.

Contadas com `cargo xtask medir` (`ui.texturas`, o máximo de cada cenário):

| Cenário | Texturas |
| --- | --- |
| ocioso num canal de texto | 18 |
| mensagens | 18 |
| seletor de figurinhas aberto e animado (35 animações) | 54 |
