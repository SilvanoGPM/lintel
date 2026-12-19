# Plugins

Tudo o que aparece na ilha vem de plugins. Cada um é um programa separado: você liga, desliga e configura cada um em **Configurações › Plugins**, e um plugin desligado não roda nem gasta memória.

| | Plugin | Resumo |
|---|---|---|
| <img src="../plugins/media/logo.svg" width="28" alt=""> | [**Mídia**](#mídia) | Música e vídeo tocando, com capa, progresso e controles |
| <img src="../plugins/sysmon/logo.svg" width="28" alt=""> | [**Recursos do sistema**](#recursos-do-sistema) | CPU, RAM, GPU, rede, disco e bateria em anéis |
| <img src="../plugins/claude/logo.svg" width="28" alt=""> | [**Claude Code**](#claude-code) | Avisos e sessões do Claude Code (Windows e WSL) |
| <img src="../plugins/dev/logo.svg" width="28" alt=""> | [**Desenvolvimento**](#desenvolvimento) | Projeto em foco: techs, branch, mudanças e portas |
| <img src="../plugins/timer/logo.svg" width="28" alt=""> | [**Timer**](#timer) | Timer, pomodoro e cronômetro |
| <img src="../plugins/habits/logo.svg" width="28" alt=""> | [**Hábitos**](#hábitos) | Hábitos com lembretes na ilha e painel com gráficos |
| <img src="../plugins/clipboard/logo.svg" width="28" alt=""> | [**Área de transferência**](#área-de-transferência) | Histórico da área de transferência, com texto e imagens |
| <img src="../plugins/favorites/logo.svg" width="28" alt=""> | [**Favoritos**](#favoritos) | Pastas e links favoritos, no Windows e no WSL |
| <img src="../plugins/scripts/logo.svg" width="28" alt=""> | [**Scripts**](#scripts) | Rode .bat, .cmd, .ps1 e .exe pela paleta ou pela ilha |
| <img src="../plugins/privacy/logo.svg" width="28" alt=""> | [**Câmera e microfone**](#câmera-e-microfone) | Câmera e microfone em uso |
| <img src="../plugins/cleanup/logo.svg" width="28" alt=""> | [**Limpeza**](#limpeza) | Espaço em disco e limpeza de temporários, node_modules e Docker |
| <img src="../plugins/notion/logo.svg" width="28" alt=""> | [**Notion**](#notion) | Lembretes de um banco e TODO rápido pela paleta |

## Mídia

<img src="../plugins/media/logo.svg" width="48" alt="" align="right">

Id: `media`

Música/vídeo tocando (Spotify, navegadores, qualquer player dos controles de mídia do Windows): capa, título (opcional também na compacta, numa linha curta), progresso com tempo decorrido e total (arraste o marcador ou clique na barra para mudar a posição, quando o player permite), ⏮ ⏯ ⏭. Clicar na capa ou no título (ou "Ir para o player" na paleta) traz o player para a frente: a janela cujo título tem o da mídia, ou, no navegador, a **aba** da mídia (achada pelo nome via UI Automation, só na barra de abas); senão, a janela do app.

## Recursos do sistema

<img src="../plugins/sysmon/logo.svg" width="48" alt="" align="right">

Id: `sysmon`

CPU, RAM, GPU, rede, disco e bateria em anéis que mudam de cor conforme enchem (verde → amarelo → vermelho). Você escolhe quais aparecem na ilha compacta sem música, com música e na expandida. Só mede com a ilha visível. Em aparelhos com bateria, avisa (mesmo com a ilha escondida, com uma leitura leve a cada 5 s) quando o carregador é conectado ou desconectado, quando a bateria fica fraca (20%) ou crítica (10%), com o tempo restante, e, se ligado, quando chega a 100%. Os limites são configuráveis. `ISLAND_FAKE_BATTERY=<arquivo>` (conteúdo "percentual,tomada", ex.: `15,0`) simula a bateria para testes.

## Claude Code

<img src="../plugins/claude/logo.svg" width="48" alt="" align="right">

Id: `claude`

A ilha aparece sozinha quando o Claude pede permissão, espera você ou termina uma tarefa (com o tempo da tarefa e o começo da resposta), com o ícone do Claude à direita. Clicar no aviso (ou no botão da sessão na expandida) traz o terminal daquela sessão para a frente e, no Windows Terminal, seleciona a **aba** dela (pelo título do console, via UI Automation; com duas abas de mesmo nome, troca o título por um instante para achar a certa). A ilha expandida lista as sessões ativas (trabalhando / pedindo permissão / esperando), quantos processos `claude` estão rodando e um **anel com o uso semanal do plano** (a porcentagem no miolo; parar o mouse em cima mostra quando o limite reinicia; a mesma consulta do `/usage`, com o login do Claude Code; no máximo a cada 5 min e só com a ilha à vista). Funciona também com o Claude Code **dentro do WSL**: "Instalar" põe os hooks no Windows e em cada distro que tem `~/.claude` (o hook chama o `.exe` da ilha pelo interop), e as sessões e processos das distros rodando entram na lista. Instala os hooks com um clique, com backup do `settings.json`.

### Integração com o Claude Code

Os hooks ficam em `~/.claude/settings.json` e chamam `lintel.exe --send claude`, que repassa o JSON do evento ao plugin pela instância que está rodando (~100 ms por chamada; sem a ilha aberta, sai na hora sem fazer nada). Eventos usados: `SessionStart`, `UserPromptSubmit`, `Notification`, `PostToolUse`, `Stop`, `SessionEnd`.

"Instalar" (Configurações › Plugins › Claude Code) faz um backup `settings.json.island-backup-AAAAMMDD-HHMMSS`, acrescenta só as entradas da ilha e preserva todo o resto (outros hooks, ordem das chaves). "Remover" tira só as entradas da ilha. Os hooks apontam para o executável que fez a instalação: se mudar o Lintel de pasta, instale de novo (o instalador faz isso sozinho).

## Desenvolvimento

<img src="../plugins/dev/logo.svg" width="48" alt="" align="right">

Id: `dev`

Acompanha o **projeto em foco** no VS Code, Cursor, Zed ou Explorer (Windows e WSL). O VS Code/Cursor dizem a pasta pelo título da janela mais o índice que eles guardam (`workspaceStorage`, inclusive `[WSL: Ubuntu]` e perfis); o Zed, pelo título mais os caminhos do banco local dele (lido como bytes, sem travar nada); o Explorer, pela aba ativa, subindo até a pasta com `.git` (ou `package.json`, `Cargo.toml`…). "Pastas de projetos" e os favoritos do plugin Favoritos completam o índice. Focar outro app limpa o projeto (terminais, a própria ilha, a barra de tarefas e o Alt+Tab não contam). **Compacta, à esquerda, só sem música:** logos das techs (Node, TypeScript, Next, Nest, React, Rust, Go, Java, Kotlin, Python, .NET, Flutter, Docker…), a branch e contadores (`↑2 ↓1 +1 ~5 −1 ?3`). **Expandida:** projeto e caminho, botões para abrir no editor, Explorer, Terminal e no GitHub/GitLab, branch e upstream, mudanças, stash, commits sem push (ou o último) e os **serviços do projeto**: portas, o que roda (`vite`, `next dev`, `npm run dev`, `http.server`…), abrir `http://localhost:porta` e encerrar (dois cliques). O git roda no Windows ou dentro do WSL (`GIT_OPTIONAL_LOCKS=0`); só atualiza com a ilha à vista, e o `git fetch` periódico é opcional. **Paleta: "Portas e processos"** lista todas as portas TCP em escuta (Windows e distros do WSL rodando) e os processos de dev sem porta; Enter duas vezes encerra a árvore do processo (ex.: `npm` → `cmd /c` → `node vite`, sem fechar o terminal), → abre "Abrir no navegador", "Encerrar só este processo", copiar PID/porta e abrir a pasta. Serviços do Windows ficam de fora (há opção para mostrar) e processos do sistema, Docker e editores são protegidos. `ISLAND_DEV_FOCUS=<pasta>` fixa o projeto (testes).

## Timer

<img src="../plugins/timer/logo.svg" width="48" alt="" align="right">

Id: `timer`

Timer, pomodoro e cronômetro, um por vez. O tempo fica na ilha compacta (anel + relógio; com "visível enquanto toca mídia", a ilha fica à vista enquanto ele corre) e os controles na expandida e na paleta: pausar/continuar, parar, +1 min (timer), pular etapa (pomodoro) e voltas (cronômetro). Na paleta, "Timer" recebe a duração: `5` (minutos), `10m chá`, `1h30`, `25 minutos`, `90s`, `2:30`; o que vier depois vira o rótulo. Ao terminar, a ilha avisa (com som, se ligado). Foco, pausas e ciclos do pomodoro são configuráveis. O tempo continua contando se a ilha reiniciar.

## Hábitos

<img src="../plugins/habits/logo.svg" width="48" alt="" align="right">

Id: `habits`

Crie hábitos com ícone (da grade ou **qualquer emoji**) e cor (das amostras, em **hexadecimal** ou no seletor de cores do Windows), **dias da semana** (ex.: academia de segunda a sexta), **meta por dia** (1x, ou "3 copos" de água: cada marcação soma 1), **vários lembretes** (12:00, 16:00, 20:00), cada um com **som próprio** (som padrão, sem som, sons do Windows ou um .wav/.mp3 seu, com ▶ para ouvir), e **links**: sites, programas ou pastas que abrem ao clicar. Na hora, a **ilha desce com o lembrete** e os botões **Feito/+1**, **Adiar** (abre a escolha do horário: as próximas meias horas e horas cheias, ou digite qualquer um, como 17:30, 1730 ou 17h) e **Não vou fazer**, que pede o **motivo** ("Sem tempo", "Cansado", "Doente"… ou texto livre); lembrete ignorado fica marcado na compacta, e com o PC desligado ou suspenso na hora vem um só aviso ("3 hábitos atrasados"). **No primeiro uso do PC no dia** (ligar ou voltar da suspensão) abre sozinha a janela **Hoje**, sem roubar o foco: os hábitos do dia por período (manhã, tarde, noite), com marcar, adiar, pular, não fiz e os links. A ilha expandida mostra o progresso do dia e os pendentes; na paleta: "Hábitos de hoje", "Painel de hábitos", "Novo hábito", "Marcar hábito" e "Não fiz um hábito". O **painel** (janela própria, nativa) traz a **visão geral**: hoje, taxa de 7 e 30 dias comparada com o período anterior, consistência por semana e por dia da semana, o ranking dos hábitos (**seguindo** a partir de 80%, **atenção** abaixo de 50%), um **heatmap estilo GitHub** de todos os hábitos e os motivos mais comuns; e, **por hábito**: sequência atual e melhor (pular e dias fora da agenda não quebram), taxa de 30 dias e desde o início, **força do hábito** (como no Loop: 30 dias seguidos levam a 80%), heatmap do ano (clique num dia para corrigir: feito, pulado, não feito com motivo), por dia da semana, **horário em que você marca**, evolução da força, por mês e os dias que não deram com o motivo. Configurações: atalhos para Hoje e painel, hora em que o dia começa (4h: marcar à 1h conta para o dia anterior), som padrão e quanto tempo o lembrete fica na ilha. Tudo fica em `habits\` na pasta de dados da ilha.

## Área de transferência

<img src="../plugins/clipboard/logo.svg" width="48" alt="" align="right">

Id: `clipboard`

Guarda os textos **e imagens** que você copia (de qualquer app) e os mostra na paleta em "Histórico da área de transferência": uma sublista pesquisável pelo texto inteiro, com hora, app, tamanho e um painel de prévia abaixo da lista. Cada texto é reconhecido: **cor** (`#hex`, `rgb()`/`rgba()`, `hsl()`, nomes do CSS) com a amostra e os outros formatos, **número** (decimal, `0x`, `0b`, `0o`) com as outras bases, e-mail, link, caminho, telefone e JSON. **→ (ou a seta › da linha) abre "Copiar como…"**: o mesmo valor em outros formatos (cor em HEX/RGB/HSL/valores/0 a 1/nome CSS; número em decimal, com separador, hexadecimal, binário e octal; caminho com `/`, do WSL, escapado e `file:///`; link sem rastreamento, só o domínio ou em Markdown; e-mail, JSON compacto ou formatado). Imagens têm miniatura e prévia (PNGs em `cache\clipboard`, apagados quando saem do histórico) e **podem ser arrastadas da paleta** para o Explorer, o navegador ou um chat: o destino recebe uma cópia (`Imagem AAAA-MM-DD HH.MM.SS.png`, em `cache\drag`, limpa ao abrir e fechar a ilha). Escolher um item copia de novo e, com "Colar direto", cola no app em que você estava. **Atalho próprio** (página do plugin ou Atalhos), inclusive **Win+V**: a ilha o captura antes do Windows. O que gerenciadores de senha marcam como privado não entra, nem o que os apps da lista "Ignorar apps" copiam. Por padrão o histórico fica só na memória (como o Win+V); "Guardar ao reiniciar" salva em `cache\clipboard.json`.

## Favoritos

<img src="../plugins/favorites/logo.svg" width="48" alt="" align="right">

Id: `favorites`

Pastas do Windows e do WSL (`\\wsl.localhost\Ubuntu\...` ou `/home/...`) para abrir no Explorer, VS Code, Zed, Cursor ou Windows Terminal. No WSL, editores e terminal abrem **dentro** da distribuição (VS Code Remote, `zed --wsl`, `wsl.exe --cd`). **Links**, como os favoritos do navegador: o título e o ícone vêm do próprio site (WinHTTP, sem serviço de terceiros; ícones em `cache\favicons`), o título pode ser editado, e os fixados viram uma barra de atalhos na ilha expandida. "Favoritos: adicionar link copiado" na paleta salva o endereço da área de transferência.

## Scripts

<img src="../plugins/scripts/logo.svg" width="48" alt="" align="right">

Id: `scripts`

Roda `.bat`, `.cmd`, `.ps1` e `.exe` pela paleta ou por botões na ilha expandida, cada um num console próprio escondido (ou visível, se você marcar), então `timeout`, `pause` e `choice` funcionam como num duplo clique. Mostra um indicador enquanto roda e avisa quando termina (ou falha, com o código de saída). Importa scripts do Raycast (lê os metadados `@raycast.*`). Scripts com "pedir confirmação" precisam de dois cliques na ilha: o primeiro vira "Rodar …?" por 3 s.

## Câmera e microfone

<img src="../plugins/privacy/logo.svg" width="48" alt="" align="right">

Id: `privacy`

Pontinho na ilha compacta enquanto algum app usa a câmera (verde) ou só o microfone (laranja), como no iPhone; a expandida lista quais apps. Ao começar, a ilha avisa por um instante ("Microfone em uso · Discord"). Lê o que o próprio Windows anota em `HKCU\...\CapabilityAccessManager\ConsentStore` e espera mudanças nessas chaves, sem ficar consultando. Dá para desligar câmera ou microfone e ignorar apps.

## Limpeza

<img src="../plugins/cleanup/logo.svg" width="48" alt="" align="right">

Id: `cleanup`

**"Espaço em disco"** (paleta, botão "Explorar" na ilha expandida ou atalho próprio) abre uma janela no estilo do WizTree: escolha a unidade e "Verificar" (sem administrador; lê a unidade inteira em segundo plano, sem seguir junções e links, e guarda o resultado em `cache\cleanup` para abrir na hora da próxima vez). **Visão geral:** árvore de pastas com barra de percentual, tamanho, alocado, itens, arquivos, pastas e data (clique no cabeçalho ordena; → / ← / Enter expandem; a linha `[N arquivos]` lista os arquivos da pasta na hora) e, ao lado, o total por extensão com o tipo do Windows. **Maiores arquivos:** os 1000 maiores da unidade. Botão direito: abrir no Explorer ou no Terminal, copiar o caminho, **mover para a Lixeira** (Del) ou excluir de vez (Shift+Del), sempre com confirmação. **Limpeza** (aba da janela e "Limpeza" na paleta): temporários (`%TEMP%` e `Windows\Temp` com mais de 24 h, Lixeira, cache de miniaturas, despejos de falha), **`node_modules` e builds** (`target`, `.next`, `obj`/`bin`, `.gradle`, `.venv`…) de projetos parados há mais de 30 dias, achados na verificação, nas "Pastas de projetos", nos projetos do plugin Desenvolvimento e nos favoritos, e dentro das distros do WSL (nunca de projeto com processo rodando nele), e **Docker/WSL**: prune de contêineres parados, imagens soltas e cache de build (imagens sem uso e volumes só se você marcar), `apt-get clean` nas distros e **compactar os discos virtuais** (`.vhdx`; para o Docker e o WSL e pede administrador), o que de fato devolve ao Windows o que o prune liberou. Temporários, caches e `node_modules` são apagados de vez; na paleta, Enter duas vezes limpa e "Limpar o recomendado" limpa tudo o que vem marcado. A ilha avisa quanto foi liberado e, a cada 10 min, se uma unidade ficar abaixo do limite (10 GB por padrão). "Só simular" mostra quanto liberaria sem apagar nada.

## Notion

<img src="../plugins/notion/logo.svg" width="48" alt="" align="right">

Id: `notion`

Conecta com um **token pessoal** (Configurações › Plugins › Notion: "Criar token…", copie, "Colar token"); ele fica no Gerenciador de Credenciais do Windows (`lintel:notion`), nunca em arquivo ou log. **Lembretes:** como a API não dá acesso às notificações do Notion, o plugin lê um banco seu (título + data) a cada poucos minutos e a ilha desce com o lembrete quando a data chega (datas sem hora usam o horário configurado; dá para avisar minutos antes). A ilha compacta mostra quantos venceram e você ainda não viu; clicar abre o banco e zera o contador. **Inserir TODO rápido** (paleta): digite e Enter salva no primeiro banco da lista "TODO: bancos"; os outros aparecem como destinos para escolher na hora. Cada banco tem os seus campos extras com valor fixo (o menu mostra só os campos daquele banco), com `{hoje}`, `{amanhã}`, `{agora}` e `{eu}`. Na escolha do banco, os bancos de uma mesma página ficam num submenu com o nome dela, e os outros mostram a página à direita (nomes repetidos, como vários "Cards" de um modelo, ficam distinguíveis). Depois de criar, a ilha avisa e clicar abre a página (no app do Notion, se instalado).

## Plugins de terceiros

Além dos embutidos, dá para instalar plugins em **Configurações › Plugins › Instalar…** (um `.zip` com o `plugin.json` e o executável), com `lintel.exe --install=plugin.zip`, ou copiando a pasta para `%APPDATA%\Lintel\plugins\<id>\`. Um plugin instalado com o mesmo id de um embutido o substitui. Para criar o seu, veja [Criar plugins](criar-plugins.md).
