# Criar plugins

Um plugin é um programa à parte que conversa com o Lintel por **JSON, uma mensagem por linha, em stdin/stdout**. Pode ser escrito em qualquer linguagem; em Rust, o crate `island-sdk` (em `crates/island-sdk`) cuida do protocolo e do loop de eventos.

## Como funciona

Cada plugin é uma pasta com um `plugin.json` (manifesto) e um executável. A ilha inicia o executável e conversa com ele por **JSON, uma mensagem por linha, em stdin/stdout**. Se um plugin fechar sozinho, a ilha continua de pé e o reinicia com espera crescente; depois de várias falhas seguidas, ele fica parado com o motivo na página dele. Os plugins ficam num Job Object: fechando a ilha, eles fecham juntos.

- **Embutidos:** os 12 que vêm com o Lintel, ao lado do `lintel.exe` (veja [Plugins](plugins.md)).
- **Instalados:** `%APPDATA%\Lintel\plugins\<id>\`. Instale em Configurações › Plugins › "Instalar…" (escolha o `.zip` do plugin ou o `plugin.json` dele), com `lintel.exe --install=plugin.zip`, ou copie a pasta à mão. O `.zip` pode ter o `plugin.json` na raiz ou dentro de uma pasta (como sai ao compactar a pasta do plugin); ele é extraído com o `tar.exe` do Windows, e a instalação confere se o executável do `main` está no pacote. Um instalado com o mesmo id de um embutido o substitui.
- **Configurações de cada plugin:** `%APPDATA%\Lintel\plugin-data\<id>.json`. A página de cada plugin nas configurações é gerada a partir do manifesto.
- **Logs:** `%APPDATA%\Lintel\logs\<id>.log` (botão "Ver log" na página do plugin).

## Passo a passo

1. Crie um crate binário que dependa de `island-sdk` (`crates/island-sdk`). Use os plugins em `plugins/` como exemplo; o de favoritos é o mais simples.
2. Escreva o `plugin.json`:

```json
{
  "id": "meu-plugin",
  "name": "Meu plugin",
  "description": "O que ele faz.",
  "version": "1.0.0",
  "main": "meu-plugin.exe",
  "icon": "E734",
  "logo": "logo.svg",
  "settings": [
    { "key": "ligado", "title": "Mostrar algo", "type": "toggle", "default": true },
    { "key": "itens", "title": "Itens", "type": "list", "add_label": "Adicionar", "item_title": "name",
      "fields": [ { "key": "name", "title": "Nome", "type": "text" },
                  { "key": "path", "title": "Pasta", "type": "path", "folder": true } ] }
  ]
}
```

3. No código:

```rust
use island_sdk::{run, ui::*, Command, Event, HostMsg, TextStyle, View};

fn main() {
    run::<()>(|ctx, rx, _tx| {
        for event in rx {
            match event {
                Event::Host(HostMsg::Init { settings, .. } | HostMsg::Settings { settings }) => {
                    ctx.view(View {
                        expanded: Some(row(vec![text("Olá da ilha", TextStyle::Body)])),
                        priority: 10,
                        ..Default::default()
                    });
                    ctx.commands(vec![Command::new("ola", "Dizer olá").icon("E8BD")]);
                }
                Event::Host(HostMsg::Action { id, .. }) if id == "ola" => { /* ... */ }
                Event::Host(HostMsg::Shutdown) => break,
                _ => {}
            }
        }
    });
}
```

### Tipos de configuração

`toggle`, `slider` (`min`, `max`, `step`, `unit`), `choice` (`options`), `multi` (`options`; vira chips), `text` (`placeholder`), `path` (`folder`, `filter` "Nome|*.a;*.b"), `list` (`fields`, `item_title`, `item_subtitle`, `add_label`, `add_pick`), `select` (menu suspenso, `options`, `placeholder`; as opções podem vir do plugin em tempo real com `Options`; cada opção pode ter `group` (submenu), `detail` (contexto à direita e depois do nome) e `scope`, que com `filter_by: "<campo>"` mostra só as opções daquele valor do campo ao lado; num `item_subtitle` com partes separadas por " · ", as partes com campos vazios somem), `hotkey` (`command`; atalho global que abre esse comando na paleta ou o executa, gravado na página do plugin e na de Atalhos; combinações reservadas pelo Windows, como Win+V, são capturadas por um gancho de teclado) e `button` (`label`, `pick: "folder" | "file"`; manda uma `Action` ao plugin).

### Mensagens

**Da ilha para o plugin:** `Init` (configurações, id, pasta de dados), `Settings` (mudaram), `Island` (escondida/compacta/expandida), `Action` (botão, comando da paleta, botão das configurações), `Primary` (clique na ilha compacta), `External` (dados de `--send`), `Palette` (a paleta abriu ou fechou: bom para atualizar comandos que envelhecem, como portas em uso), `Shutdown`.

**Do plugin para a ilha:** `View` (conteúdo da ilha compacta, seção da expandida, prioridade, "quero ficar visível"; com `ambient`, é conteúdo de fundo: não tira os outros plugins do conjunto "sozinho" da compacta e o lado esquerdo dele só aparece quando nenhum outro plugin tem algo à esquerda, como a música), `Commands` (itens da paleta; com `input` o comando recebe um texto, e com `choices` também um destino: `value` chega como `{ "text", "choice" }`; com `children`, escolher o comando abre uma sublista pesquisável, que não aparece na busca geral; os itens podem ter `image` (miniatura), `color` (amostra), `tag` (rótulo à direita), `preview` (imagem) e `preview_text` (texto) para o painel de prévia, `file`/`file_name` (arquivo arrastável da paleta para outros apps) e os próprios `children` (variações abertas com →)), `Alert` / `Dismiss` (avisos que fazem a ilha descer), `SetSettings` (salvar configurações), `Options` (opções de um `select`, por chave ou "lista.campo"), `Status` (linha na página do plugin), `Log`.

`icon` é o glifo usado na paleta; `logo` (opcional) é um SVG na pasta do plugin, mostrado nas configurações (lista de plugins e cabeçalho da página dele).

### Interface

O plugin descreve nós (`row`, `column`, `text`, `icon` (glifo Segoe Fluent), `image` / `image_on` (com fundo), `svg`, `ring`, `progress` (com `seekable` + uma ação, vira arrastável e manda a fração 0..1 em `value`), `equalizer`, `button`, `text_button`, `spinner`, `burst` (logo em raios; animado = pontas pulsando em onda), `dot`) e a ilha os desenha, com animações de entrada, saída e mudança. Itens com ação entram na navegação por teclado da expandida. Qualquer nó pode ter `tooltip`: uma dica (uma ou mais linhas) que aparece embaixo dele quando o mouse para em cima.

### Cores

Além de `#RRGGBB` / `#RRGGBBAA`, os nós aceitam as cores do tema pelo nome: `text`, `dim` (ou `muted`), `icon`, `accent`, `surface`, `track`, `background`, `border`, `green` (`success`), `yellow`, `orange` (`warning`), `red` (`danger`), `blue` (`info`) e `purple`, com alfa opcional (`text:0.6`). Com "Adaptar as cores dos plugins" ligado no tema (padrão), branco, cinzas e as cores de sistema conhecidas (`#30D158`, `#FF453A`, `#0A84FF`…) também viram as do tema; cores de marca ficam como estão. No tema Escuro nada muda.

### Distribuir

Para distribuir: um `.zip` com `plugin.json` + o executável (e o `logo.svg`, se houver). Qualquer linguagem que leia e escreva JSON em stdin/stdout serve.
