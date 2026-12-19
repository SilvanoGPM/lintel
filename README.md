# Dynamic Island para Windows (protótipo)

Um "notch" preto colado no topo da tela, por cima dos outros apps, com cantos côncavos ("orelhas") ligando-o à borda. Fica escondido e cresce a partir do topo quando o mouse encosta lá.

O núcleo é mínimo: a ilha, a **paleta de comandos**, as configurações e um **host de plugins**. Todo o conteúdo (mídia, recursos do sistema, scripts, Claude Code, favoritos, o projeto em que você está programando) vem de plugins, que são programas separados. Você liga, desliga, instala e remove cada um.

- **Stack:** Rust + `Windows.UI.Composition` + Direct2D/DirectWrite + WIC, com a crate `windows`.
- **Leve:** medido como no Gerenciador de Tarefas (memória privada), com os 5 plugins ligados, ~23 MB no total com a ilha escondida:

  | Processo | Memória |
  |---|---|
  | ilha (`dynamic-island.exe`) | ~12–16 MB |
  | recursos do sistema | ~7 MB (contadores de GPU do Windows) |
  | mídia | ~1,5 MB |
  | Claude Code | ~1 MB |
  | favoritos, scripts | < 1 MB cada |

  Plugin desligado não roda e não gasta nada. CPU praticamente zero parada.
- **Animações:** molas físicas que rodam no compositor (DWM), fora da thread do app.

## Rodar

```powershell
cargo build --release      # compila a ilha e os plugins (workspace)
.\target\release\dynamic-island.exe
```

- Encoste o mouse no topo da tela: o notch cresce a partir da borda. Clique para expandir.
- **Atalho da ilha** (padrão Win+Backspace, configurável): abre/fecha a ilha expandida.
- **Atalho da paleta** (padrão Win+Shift+F12, configurável): abre a paleta de comandos.
- **Atalho de fixar** (sem padrão, configurável): fixa a ilha à vista ou a solta, alternando
  "Sempre visível". Também na paleta: "Fixar ou soltar a ilha".
- **Win sozinha**: qualquer um dos dois atalhos pode ser só a tecla Win (grave apertando e
  soltando a Win). Um gancho de teclado percebe a Win apertada e solta sem outra tecla no
  meio, dispara o atalho e impede o menu Iniciar de abrir; combinações como Win+E e Win+D
  continuam normais. O menu Iniciar segue acessível pelo botão da barra ou por Ctrl+Esc.
- **Ícone na bandeja:** clique abre/fecha a ilha. O menu tem "Paleta de comandos", "Configurações…", "Iniciar com o Windows" e "Sair". **Botão direito** na ilha abre o mesmo menu.
- A ilha some sozinha com um app em tela cheia.

## Paleta de comandos

Uma caixa de busca no topo da tela (estilo Raycast/PowerToys Run). Busca aproximada por iniciais e começo de palavras ("vsc" acha "Visual Studio Code"). Encontra:

- **Comandos dos plugins:** tocar/pausar, rodar um script, abrir um favorito no VS Code/Zed/Explorer/Terminal, ir para uma sessão do Claude, abrir o Gerenciador de Tarefas...
- **A própria ilha:** abrir, cada página de configurações, cada plugin, instalar plugin, reiniciar plugins.
- **Windows:** apps instalados (com ícone), páginas das Configurações do Windows (Bluetooth, som, tela...), ações do sistema (bloquear, suspender, reiniciar, desligar).
- **Calculadora:** digite uma conta (`2+2*10`); Enter copia o resultado.

↑↓ navegam, Enter executa, Esc fecha (aberta pela lupa da ilha expandida, o Esc volta para a ilha). Ações marcadas com "pedir confirmação" precisam de Enter duas vezes.

**Comandos que recebem texto** (ex.: "Inserir TODO rápido"): o Enter abre um campo com o nome do comando num chip à esquerda; digite e aperte Enter para enviar. Quando o comando tem destinos (bancos do Notion, por exemplo), aparece uma linha por destino, com o padrão primeiro: ↓ e Enter escolhe outro. Esc, ou Backspace com o campo vazio, volta para a busca.

**Ordem:** sem nada digitado, os mais usados vêm primeiro (uso recente e frequente), depois os fixados pelos plugins (scripts e favoritos marcados "na ilha expandida"). Buscando, o uso só empurra para cima o que já casa bem com o texto, para um acerto fraco não passar na frente de um bom. A lista se atualiza sozinha quando os plugins mudam os comandos deles, sem tirar a seleção do item em que você está.

## Teclado na ilha

Aberta pelo atalho, a ilha pega o teclado (como a paleta) e o devolve para a janela de antes ao fechar:

- **Tab / Shift+Tab:** próximo/anterior item clicável da expandida (botões, linhas, capa...).
- **Setas:** o item mais próximo naquela direção.
- **Enter / Espaço:** ativa o item com o anel de foco. Na compacta, expande.
- **Esc:** fecha.

## Plugins

Cada plugin é uma pasta com um `plugin.json` (manifesto) e um executável. A ilha inicia o executável e conversa com ele por **JSON, uma mensagem por linha, em stdin/stdout**. Se um plugin fechar sozinho, a ilha continua de pé e o reinicia com espera crescente; depois de várias falhas seguidas, ele fica parado com o motivo na página dele. Os plugins ficam num Job Object: fechando a ilha, eles fecham juntos.

- **Embutidos:** os 12 abaixo, ao lado do `dynamic-island.exe`.
- **Instalados:** `%APPDATA%\dynamic-island\plugins\<id>\`. Instale em Configurações › Plugins › "Instalar…" (escolha o `.zip` do plugin ou o `plugin.json` dele), com `dynamic-island.exe --install=plugin.zip`, ou copie a pasta à mão. O `.zip` pode ter o `plugin.json` na raiz ou dentro de uma pasta (como sai ao compactar a pasta do plugin); ele é extraído com o `tar.exe` do Windows, e a instalação confere se o executável do `main` está no pacote. Um instalado com o mesmo id de um embutido o substitui.
- **Configurações de cada plugin:** `%APPDATA%\dynamic-island\plugin-data\<id>.json`. A página de cada plugin nas configurações é gerada a partir do manifesto.
- **Logs:** `%APPDATA%\dynamic-island\logs\<id>.log` (botão "Ver log" na página do plugin).

### Plugins incluídos

| Plugin | O que faz |
|---|---|
| **Mídia** (`media`) | Música/vídeo tocando (Spotify, navegadores, qualquer player dos controles de mídia do Windows): capa, título (opcional também na compacta, numa linha curta), progresso com tempo decorrido e total (arraste o marcador ou clique na barra para mudar a posição, quando o player permite), ⏮ ⏯ ⏭. Clicar na capa ou no título (ou "Ir para o player" na paleta) traz o player para a frente: a janela cujo título tem o da mídia, ou, no navegador, a **aba** da mídia (achada pelo nome via UI Automation, só na barra de abas); senão, a janela do app. |
| **Recursos do sistema** (`sysmon`) | CPU, RAM, GPU, rede, disco e bateria em anéis que mudam de cor conforme enchem (verde → amarelo → vermelho). Você escolhe quais aparecem na ilha compacta sem música, com música e na expandida. Só mede com a ilha visível. Em aparelhos com bateria, avisa (mesmo com a ilha escondida, com uma leitura leve a cada 5 s) quando o carregador é conectado ou desconectado, quando a bateria fica fraca (20%) ou crítica (10%), com o tempo restante, e, se ligado, quando chega a 100%. Os limites são configuráveis. `ISLAND_FAKE_BATTERY=<arquivo>` (conteúdo "percentual,tomada", ex.: `15,0`) simula a bateria para testes. |
| **Scripts** (`scripts`) | Roda `.bat`, `.cmd`, `.ps1` e `.exe` pela paleta ou por botões na ilha expandida, cada um num console próprio escondido (ou visível, se você marcar), então `timeout`, `pause` e `choice` funcionam como num duplo clique. Mostra um indicador enquanto roda e avisa quando termina (ou falha, com o código de saída). Importa scripts do Raycast (lê os metadados `@raycast.*`). Scripts com "pedir confirmação" precisam de dois cliques na ilha: o primeiro vira "Rodar …?" por 3 s. |
| **Claude Code** (`claude`) | A ilha aparece sozinha quando o Claude pede permissão, espera você ou termina uma tarefa (com o tempo da tarefa e o começo da resposta), com o ícone do Claude à direita. Clicar no aviso (ou no botão da sessão na expandida) traz o terminal daquela sessão para a frente e, no Windows Terminal, seleciona a **aba** dela (pelo título do console, via UI Automation; com duas abas de mesmo nome, troca o título por um instante para achar a certa). A ilha expandida lista as sessões ativas (trabalhando / pedindo permissão / esperando), quantos processos `claude` estão rodando e um **anel com o uso semanal do plano** (a porcentagem no miolo; parar o mouse em cima mostra quando o limite reinicia; a mesma consulta do `/usage`, com o login do Claude Code; no máximo a cada 5 min e só com a ilha à vista). Funciona também com o Claude Code **dentro do WSL**: "Instalar" põe os hooks no Windows e em cada distro que tem `~/.claude` (o hook chama o `.exe` da ilha pelo interop), e as sessões e processos das distros rodando entram na lista. Instala os hooks com um clique, com backup do `settings.json`. |
| **Favoritos** (`favorites`) | Pastas do Windows e do WSL (`\\wsl.localhost\Ubuntu\...` ou `/home/...`) para abrir no Explorer, VS Code, Zed, Cursor ou Windows Terminal. No WSL, editores e terminal abrem **dentro** da distribuição (VS Code Remote, `zed --wsl`, `wsl.exe --cd`). **Links**, como os favoritos do navegador: o título e o ícone vêm do próprio site (WinHTTP, sem serviço de terceiros; ícones em `cache\favicons`), o título pode ser editado, e os fixados viram uma barra de atalhos na ilha expandida. "Favoritos: adicionar link copiado" na paleta salva o endereço da área de transferência. |
| **Câmera e microfone** (`privacy`) | Pontinho na ilha compacta enquanto algum app usa a câmera (verde) ou só o microfone (laranja), como no iPhone; a expandida lista quais apps. Ao começar, a ilha avisa por um instante ("Microfone em uso · Discord"). Lê o que o próprio Windows anota em `HKCU\...\CapabilityAccessManager\ConsentStore` e espera mudanças nessas chaves, sem ficar consultando. Dá para desligar câmera ou microfone e ignorar apps. |
| **Timer** (`timer`) | Timer, pomodoro e cronômetro, um por vez. O tempo fica na ilha compacta (anel + relógio; com "visível enquanto toca mídia", a ilha fica à vista enquanto ele corre) e os controles na expandida e na paleta: pausar/continuar, parar, +1 min (timer), pular etapa (pomodoro) e voltas (cronômetro). Na paleta, "Timer" recebe a duração: `5` (minutos), `10m chá`, `1h30`, `25 minutos`, `90s`, `2:30`; o que vier depois vira o rótulo. Ao terminar, a ilha avisa (com som, se ligado). Foco, pausas e ciclos do pomodoro são configuráveis. O tempo continua contando se a ilha reiniciar. |
| **Área de transferência** (`clipboard`) | Guarda os textos **e imagens** que você copia (de qualquer app) e os mostra na paleta em "Histórico da área de transferência": uma sublista pesquisável pelo texto inteiro, com hora, app, tamanho e um painel de prévia abaixo da lista. Cada texto é reconhecido: **cor** (`#hex`, `rgb()`/`rgba()`, `hsl()`, nomes do CSS) com a amostra e os outros formatos, **número** (decimal, `0x`, `0b`, `0o`) com as outras bases, e-mail, link, caminho, telefone e JSON. **→ (ou a seta › da linha) abre "Copiar como…"**: o mesmo valor em outros formatos (cor em HEX/RGB/HSL/valores/0 a 1/nome CSS; número em decimal, com separador, hexadecimal, binário e octal; caminho com `/`, do WSL, escapado e `file:///`; link sem rastreamento, só o domínio ou em Markdown; e-mail, JSON compacto ou formatado). Imagens têm miniatura e prévia (PNGs em `cache\clipboard`, apagados quando saem do histórico) e **podem ser arrastadas da paleta** para o Explorer, o navegador ou um chat: o destino recebe uma cópia (`Imagem AAAA-MM-DD HH.MM.SS.png`, em `cache\drag`, limpa ao abrir e fechar a ilha). Escolher um item copia de novo e, com "Colar direto", cola no app em que você estava. **Atalho próprio** (página do plugin ou Atalhos), inclusive **Win+V**: a ilha o captura antes do Windows. O que gerenciadores de senha marcam como privado não entra, nem o que os apps da lista "Ignorar apps" copiam. Por padrão o histórico fica só na memória (como o Win+V); "Guardar ao reiniciar" salva em `cache\clipboard.json`. |
| **Desenvolvimento** (`dev`) | Acompanha o **projeto em foco** no VS Code, Cursor, Zed ou Explorer (Windows e WSL). O VS Code/Cursor dizem a pasta pelo título da janela mais o índice que eles guardam (`workspaceStorage`, inclusive `[WSL: Ubuntu]` e perfis); o Zed, pelo título mais os caminhos do banco local dele (lido como bytes, sem travar nada); o Explorer, pela aba ativa, subindo até a pasta com `.git` (ou `package.json`, `Cargo.toml`…). "Pastas de projetos" e os favoritos do plugin Favoritos completam o índice. Focar outro app limpa o projeto (terminais, a própria ilha, a barra de tarefas e o Alt+Tab não contam). **Compacta, à esquerda, só sem música:** logos das techs (Node, TypeScript, Next, Nest, React, Rust, Go, Java, Kotlin, Python, .NET, Flutter, Docker…), a branch e contadores (`↑2 ↓1 +1 ~5 −1 ?3`). **Expandida:** projeto e caminho, botões para abrir no editor, Explorer, Terminal e no GitHub/GitLab, branch e upstream, mudanças, stash, commits sem push (ou o último) e os **serviços do projeto**: portas, o que roda (`vite`, `next dev`, `npm run dev`, `http.server`…), abrir `http://localhost:porta` e encerrar (dois cliques). O git roda no Windows ou dentro do WSL (`GIT_OPTIONAL_LOCKS=0`); só atualiza com a ilha à vista, e o `git fetch` periódico é opcional. **Paleta: "Portas e processos"** lista todas as portas TCP em escuta (Windows e distros do WSL rodando) e os processos de dev sem porta; Enter duas vezes encerra a árvore do processo (ex.: `npm` → `cmd /c` → `node vite`, sem fechar o terminal), → abre "Abrir no navegador", "Encerrar só este processo", copiar PID/porta e abrir a pasta. Serviços do Windows ficam de fora (há opção para mostrar) e processos do sistema, Docker e editores são protegidos. `ISLAND_DEV_FOCUS=<pasta>` fixa o projeto (testes). |
| **Limpeza** (`cleanup`) | **"Espaço em disco"** (paleta, botão "Explorar" na ilha expandida ou atalho próprio) abre uma janela no estilo do WizTree: escolha a unidade e "Verificar" (sem administrador; lê a unidade inteira em segundo plano, sem seguir junções e links, e guarda o resultado em `cache\cleanup` para abrir na hora da próxima vez). **Visão geral:** árvore de pastas com barra de percentual, tamanho, alocado, itens, arquivos, pastas e data (clique no cabeçalho ordena; → / ← / Enter expandem; a linha `[N arquivos]` lista os arquivos da pasta na hora) e, ao lado, o total por extensão com o tipo do Windows. **Maiores arquivos:** os 1000 maiores da unidade. Botão direito: abrir no Explorer ou no Terminal, copiar o caminho, **mover para a Lixeira** (Del) ou excluir de vez (Shift+Del), sempre com confirmação. **Limpeza** (aba da janela e "Limpeza" na paleta): temporários (`%TEMP%` e `Windows\Temp` com mais de 24 h, Lixeira, cache de miniaturas, despejos de falha), **`node_modules` e builds** (`target`, `.next`, `obj`/`bin`, `.gradle`, `.venv`…) de projetos parados há mais de 30 dias, achados na verificação, nas "Pastas de projetos", nos projetos do plugin Desenvolvimento e nos favoritos, e dentro das distros do WSL (nunca de projeto com processo rodando nele), e **Docker/WSL**: prune de contêineres parados, imagens soltas e cache de build (imagens sem uso e volumes só se você marcar), `apt-get clean` nas distros e **compactar os discos virtuais** (`.vhdx`; para o Docker e o WSL e pede administrador), o que de fato devolve ao Windows o que o prune liberou. Temporários, caches e `node_modules` são apagados de vez; na paleta, Enter duas vezes limpa e "Limpar o recomendado" limpa tudo o que vem marcado. A ilha avisa quanto foi liberado e, a cada 10 min, se uma unidade ficar abaixo do limite (10 GB por padrão). "Só simular" mostra quanto liberaria sem apagar nada. |
| **Hábitos** (`habits`) | Crie hábitos com ícone (da grade ou **qualquer emoji**) e cor (das amostras, em **hexadecimal** ou no seletor de cores do Windows), **dias da semana** (ex.: academia de segunda a sexta), **meta por dia** (1x, ou "3 copos" de água: cada marcação soma 1), **vários lembretes** (12:00, 16:00, 20:00), cada um com **som próprio** (som padrão, sem som, sons do Windows ou um .wav/.mp3 seu, com ▶ para ouvir), e **links**: sites, programas ou pastas que abrem ao clicar. Na hora, a **ilha desce com o lembrete** e os botões **Feito/+1**, **Adiar** (abre a escolha do horário: as próximas meias horas e horas cheias, ou digite qualquer um, como 17:30, 1730 ou 17h) e **Não vou fazer**, que pede o **motivo** ("Sem tempo", "Cansado", "Doente"… ou texto livre); lembrete ignorado fica marcado na compacta, e com o PC desligado ou suspenso na hora vem um só aviso ("3 hábitos atrasados"). **No primeiro uso do PC no dia** (ligar ou voltar da suspensão) abre sozinha a janela **Hoje**, sem roubar o foco: os hábitos do dia por período (manhã, tarde, noite), com marcar, adiar, pular, não fiz e os links. A ilha expandida mostra o progresso do dia e os pendentes; na paleta: "Hábitos de hoje", "Painel de hábitos", "Novo hábito", "Marcar hábito" e "Não fiz um hábito". O **painel** (janela própria, nativa) traz a **visão geral**: hoje, taxa de 7 e 30 dias comparada com o período anterior, consistência por semana e por dia da semana, o ranking dos hábitos (**seguindo** a partir de 80%, **atenção** abaixo de 50%), um **heatmap estilo GitHub** de todos os hábitos e os motivos mais comuns; e, **por hábito**: sequência atual e melhor (pular e dias fora da agenda não quebram), taxa de 30 dias e desde o início, **força do hábito** (como no Loop: 30 dias seguidos levam a 80%), heatmap do ano (clique num dia para corrigir: feito, pulado, não feito com motivo), por dia da semana, **horário em que você marca**, evolução da força, por mês e os dias que não deram com o motivo. Configurações: atalhos para Hoje e painel, hora em que o dia começa (4h: marcar à 1h conta para o dia anterior), som padrão e quanto tempo o lembrete fica na ilha. Tudo fica em `habits\` na pasta de dados da ilha. |
| **Notion** (`notion`) | Conecta com um **token pessoal** (Configurações › Plugins › Notion: "Criar token…", copie, "Colar token"); ele fica no Gerenciador de Credenciais do Windows (`dynamic-island:notion`), nunca em arquivo ou log. **Lembretes:** como a API não dá acesso às notificações do Notion, o plugin lê um banco seu (título + data) a cada poucos minutos e a ilha desce com o lembrete quando a data chega (datas sem hora usam o horário configurado; dá para avisar minutos antes). A ilha compacta mostra quantos venceram e você ainda não viu; clicar abre o banco e zera o contador. **Inserir TODO rápido** (paleta): digite e Enter salva no primeiro banco da lista "TODO: bancos"; os outros aparecem como destinos para escolher na hora. Cada banco tem os seus campos extras com valor fixo (o menu mostra só os campos daquele banco), com `{hoje}`, `{amanhã}`, `{agora}` e `{eu}`. Na escolha do banco, os bancos de uma mesma página ficam num submenu com o nome dela, e os outros mostram a página à direita (nomes repetidos, como vários "Cards" de um modelo, ficam distinguíveis). Depois de criar, a ilha avisa e clicar abre a página (no app do Notion, se instalado). |

### Integração com o Claude Code

Os hooks ficam em `~/.claude/settings.json` e chamam `dynamic-island.exe --send claude`, que repassa o JSON do evento ao plugin pela instância que está rodando (~100 ms por chamada; sem a ilha aberta, sai na hora sem fazer nada). Eventos usados: `SessionStart`, `UserPromptSubmit`, `Notification`, `PostToolUse`, `Stop`, `SessionEnd`.

"Instalar" (Configurações › Plugins › Claude Code) faz um backup `settings.json.island-backup-AAAAMMDD-HHMMSS`, acrescenta só as entradas da ilha e preserva todo o resto (outros hooks, ordem das chaves). "Remover" tira só as entradas da ilha. Os hooks apontam para o executável que fez a instalação: se mudar a ilha de pasta, instale de novo.

### Como criar um plugin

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

Tipos de configuração: `toggle`, `slider` (`min`, `max`, `step`, `unit`), `choice` (`options`), `multi` (`options`; vira chips), `text` (`placeholder`), `path` (`folder`, `filter` "Nome|*.a;*.b"), `list` (`fields`, `item_title`, `item_subtitle`, `add_label`, `add_pick`), `select` (menu suspenso, `options`, `placeholder`; as opções podem vir do plugin em tempo real com `Options`; cada opção pode ter `group` (submenu), `detail` (contexto à direita e depois do nome) e `scope`, que com `filter_by: "<campo>"` mostra só as opções daquele valor do campo ao lado; num `item_subtitle` com partes separadas por " · ", as partes com campos vazios somem), `hotkey` (`command`; atalho global que abre esse comando na paleta ou o executa, gravado na página do plugin e na de Atalhos; combinações reservadas pelo Windows, como Win+V, são capturadas por um gancho de teclado) e `button` (`label`, `pick: "folder" | "file"`; manda uma `Action` ao plugin).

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

**Da ilha para o plugin:** `Init` (configurações, id, pasta de dados), `Settings` (mudaram), `Island` (escondida/compacta/expandida), `Action` (botão, comando da paleta, botão das configurações), `Primary` (clique na ilha compacta), `External` (dados de `--send`), `Palette` (a paleta abriu ou fechou: bom para atualizar comandos que envelhecem, como portas em uso), `Shutdown`.

**Do plugin para a ilha:** `View` (conteúdo da ilha compacta, seção da expandida, prioridade, "quero ficar visível"; com `ambient`, é conteúdo de fundo: não tira os outros plugins do conjunto "sozinho" da compacta e o lado esquerdo dele só aparece quando nenhum outro plugin tem algo à esquerda, como a música), `Commands` (itens da paleta; com `input` o comando recebe um texto, e com `choices` também um destino: `value` chega como `{ "text", "choice" }`; com `children`, escolher o comando abre uma sublista pesquisável, que não aparece na busca geral; os itens podem ter `image` (miniatura), `color` (amostra), `tag` (rótulo à direita), `preview` (imagem) e `preview_text` (texto) para o painel de prévia, `file`/`file_name` (arquivo arrastável da paleta para outros apps) e os próprios `children` (variações abertas com →)), `Alert` / `Dismiss` (avisos que fazem a ilha descer), `SetSettings` (salvar configurações), `Options` (opções de um `select`, por chave ou "lista.campo"), `Status` (linha na página do plugin), `Log`.

`icon` é o glifo usado na paleta; `logo` (opcional) é um SVG na pasta do plugin, mostrado nas configurações (lista de plugins e cabeçalho da página dele).

**Interface:** o plugin descreve nós (`row`, `column`, `text`, `icon` (glifo Segoe Fluent), `image` / `image_on` (com fundo), `svg`, `ring`, `progress` (com `seekable` + uma ação, vira arrastável e manda a fração 0..1 em `value`), `equalizer`, `button`, `text_button`, `spinner`, `burst` (logo em raios; animado = pontas pulsando em onda), `dot`) e a ilha os desenha, com animações de entrada, saída e mudança. Itens com ação entram na navegação por teclado da expandida. Qualquer nó pode ter `tooltip`: uma dica (uma ou mais linhas) que aparece embaixo dele quando o mouse para em cima.

**Cores:** além de `#RRGGBB` / `#RRGGBBAA`, os nós aceitam as cores do tema pelo nome: `text`, `dim` (ou `muted`), `icon`, `accent`, `surface`, `track`, `background`, `border`, `green` (`success`), `yellow`, `orange` (`warning`), `red` (`danger`), `blue` (`info`) e `purple`, com alfa opcional (`text:0.6`). Com "Adaptar as cores dos plugins" ligado no tema (padrão), branco, cinzas e as cores de sistema conhecidas (`#30D158`, `#FF453A`, `#0A84FF`…) também viram as do tema; cores de marca ficam como estão. No tema Escuro nada muda.

Para distribuir: um `.zip` com `plugin.json` + o executável (e o `logo.svg`, se houver). Qualquer linguagem que leia e escreva JSON em stdin/stdout serve.

## Linha de comando (atalhos, scripts e hooks)

Com a ilha rodando, uma segunda chamada do `dynamic-island.exe` manda o pedido para ela e sai:

| Comando | Efeito |
|---|---|
| `--settings[=página]` | Abre as configurações (`geral`, `aparecer`, `atalho`, `posicao`, `aparencia`, `tema` (editor do tema em uso), `plugins`, `plugin:<id>`). |
| `--palette[=texto]` | Abre a paleta (já com uma busca). |
| `--expand` | Abre a ilha expandida. |
| `--tooltip=x,y` | Mostra a dica do elemento naquele ponto (px da janela da ilha), como se o mouse parasse ali (testes). |
| `--install=<arquivo.zip\|pasta>` | Instala um plugin e mostra o resultado na página de plugins (também funciona com a ilha fechada). |
| `--action=<plugin>:<id> [--value=texto-ou-json]` | Executa uma ação de um plugin (ex.: `--action=scripts:import --value=C:\pasta`). |
| `--send <plugin>` | Lê um JSON do stdin e entrega ao plugin (usado pelos hooks do Claude). |

## Configurações

"Configurações…" no menu ou `--settings`. Tudo vale na hora. O arquivo fica em `%APPDATA%\dynamic-island\config.toml` e pode ser editado à mão.

| Página | Opções |
|---|---|
| Geral | Iniciar com o Windows, esconder em tela cheia, abrir a pasta do arquivo, restaurar padrões |
| Aparecer | Aparecer ao encostar no topo, atraso para aparecer, área de ativação, atraso para esconder |
| Comportamento | Expandir ao parar o mouse em cima (+ atraso), clique na ilha compacta, sempre visível, visível enquanto toca mídia |
| Atalho | Atalhos da ilha, da paleta e de fixar (gravar a combinação; avisa se outro programa já a usa), alternar ou só abrir, abrir expandida ou compacta, fechar sozinha |
| Posição | Monitor, posição horizontal livre (a ilha pode ser **arrastada** com a página aberta), centralizar |
| Aparência | Tema (galeria, personalizar, importar/exportar, copiar/colar), tamanho (escala tudo), largura máxima da compacta, largura da expandida, opacidade, blur do fundo, velocidade das animações |
| Plugins | Ligar/desligar, configurar, reiniciar, ver log, remover e instalar plugins |

### Temas

O tema vale para a ilha, a paleta e as dicas. Prontos: Escuro (padrão), Claro, Dracula, Monokai, Sublime (Mariana), One Dark, Nord, Solarized Dark e Light, Gruvbox Dark, Tokyo Night, Catppuccin Mocha e Latte, GitHub Dark e Light, Rosé Pine, Night Owl, Ayu Mirage e Alto contraste.

Em **Aparência › Personalizar** dá para mudar 15 cores (fundo, fundo final, texto, texto secundário, ícones, destaque, superfície, trilhos, borda e as cores de sistema), fundo sólido ou em gradiente (vertical ou horizontal), fonte, cantos da compacta e da expandida, orelhas, espessura da borda e se as cores dos plugins se adaptam. Os prontos não mudam: a primeira mudança num deles cria a sua cópia (ex.: "Dracula (personalizado)").

Os temas do usuário ficam em `%APPDATA%\dynamic-island\themes\<nome>.json` (o `config.toml` guarda `theme = "dracula"` ou `theme = "user:<nome>"`). **Exportar…** grava o tema em uso num `.json`; **Importar…** e **Colar** aceitam o mesmo formato (campos que faltam vêm do Escuro):

```json
{
  "format": "dynamic-island-theme", "version": 1, "name": "Meu tema", "author": "",
  "colors": { "background": "#282A36", "background_end": "#1E1F29", "text": "#F8F8F2", "accent": "#BD93F9" },
  "gradient": "solid", "border_width": 0,
  "shape": { "compact_radius": 14, "expanded_radius": 28, "ears": true },
  "font": "", "system_accent": false, "adapt_plugin_colors": true
}
```

## Variáveis de ambiente (testes/diagnóstico)

| Variável | Efeito |
|---|---|
| `ISLAND_INSTANCE=nome` | Roda uma instância separada (outra janela, outro canal da linha de comando). |
| `ISLAND_CONFIG=C:\caminho\teste.toml` | Usa outro arquivo de configurações. Plugins, dados e logs ficam na pasta dele (testes isolados). |
| `ISLAND_TEST_NOACTIVATE=1` | Paleta e configurações abrem sem roubar o foco (testes automatizados). |
| `ISLAND_TEST_SETTINGS_FG=1` | Trata as configurações como janela em primeiro plano (para testar a ilha escondida por baixo delas sem tirar o foco). |
| `ISLAND_SETTINGS_AT=x,y` | Abre as configurações nessa posição. |
| `ISLAND_D3D=hardware` | Desenha com a GPU (o padrão, WARP, gasta ~50 MB a menos). |
| `ISLAND_HABITS_NOW=2026-12-19T15:59` | Hábitos: relógio falso (começa nessa hora e anda normalmente), para ver lembretes sem esperar. |
| `ISLAND_HABITS_DEMO=1` | Hábitos: com os dados vazios, cria 6 hábitos de exemplo com 150 dias de histórico. |
| `ISLAND_HABITS_AT=x,y` | Hábitos: abre as janelas Hoje e painel nessa posição (ex.: fora da tela). |
| `ISLAND_HABITS_PRESENT=1` | Hábitos: considera o usuário presente (testa a janela Hoje do começo do dia sem mexer no PC). |

Com o plugin Hábitos, `--action=habits:snapshot --value=C:\pasta` desenha cada tela (Hoje, visão geral, cada hábito, editor) em PNG, sem abrir janela.

## Player de teste

```powershell
cargo run --release --example fake_player -- C:\caminho\audio.wav C:\caminho\capa.png "Título" "Artista" 120
```

## Estrutura

```
src/main.rs         bootstrap: DPI, COM/WinRT, DispatcherQueue, instância única
src/window.rs       HWND da ilha, estados, região clicável, atalhos, tela cheia, avisos, roteamento de ações
src/island.rs       o notch: corpo + orelhas, material, molas
src/scene.rs        desenha os nós de UI dos plugins (layout, animações, cliques)
src/plugins.rs      host de plugins: descoberta, processos, Job Object, protocolo, reinício, instalação
src/palette.rs      paleta de comandos (busca, apps, Configurações do Windows, calculadora)
src/settings.rs     janela de configurações (núcleo + páginas geradas dos manifestos)
src/ipc.rs          linha de comando para a instância que está rodando
src/config.rs       config.toml
src/tray.rs         ícone na bandeja
src/compositor.rs   molas e helpers do compositor
src/render.rs       D3D11 → D2D → superfícies de composição; texto e imagens
src/textedit.rs     caixa de texto (paleta e configurações)
crates/island-sdk/  SDK dos plugins (protocolo, nós de UI, loop de eventos)
crates/island-http/ cliente HTTP mínimo (WinHTTP) para os plugins
plugins/*/          plugins embutidos (media, sysmon, scripts, claude, favorites, notion, clipboard, timer, privacy, dev, cleanup, habits)
examples/           player de teste
```
