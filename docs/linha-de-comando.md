# Linha de comando

Com o Lintel rodando, uma segunda chamada do `lintel.exe` manda o pedido para ele e sai. Serve para atalhos, scripts e hooks.

| Comando | Efeito |
|---|---|
| `--settings[=página]` | Abre as configurações (`geral`, `aparecer`, `atalho`, `posicao`, `aparencia`, `tema` (editor do tema em uso), `plugins`, `plugin:<id>`). |
| `--palette[=texto]` | Abre a paleta (já com uma busca). |
| `--expand` | Abre a ilha expandida. |
| `--quit` | Fecha o Lintel que está rodando, como o "Sair" da bandeja (não abre um se não houver). |
| `--install=<arquivo.zip\|pasta>` | Instala um plugin e mostra o resultado na página de plugins (também funciona com o Lintel fechado). |
| `--action=<plugin>:<id> [--value=texto-ou-json]` | Executa uma ação de um plugin (ex.: `--action=timer:pomodoro`, `--action=scripts:import --value=C:\pasta`). |
| `--send <plugin>` | Lê um JSON do stdin e entrega ao plugin (usado pelos hooks do Claude Code). |
| `--tooltip=x,y` | Mostra a dica do elemento naquele ponto (px da janela da ilha), como se o mouse parasse ali (testes). |

O executável instalado fica em `%LOCALAPPDATA%\Programs\Lintel\lintel.exe`.
