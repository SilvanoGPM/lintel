<p align="center"><img src="assets/lintel.png" width="96" alt=""></p>

<h1 align="center">Lintel</h1>

<p align="center">
  <b>Uma ilha no topo da tela do Windows</b> para a música, os avisos, o timer, o Claude Code e o projeto em que você está trabalhando.<br>
  Aparece quando você precisa e some quando não precisa.
</p>

<p align="center">
  <a href="https://github.com/SilvanoGPM/lintel/releases/latest"><img alt="Última versão" src="https://img.shields.io/github/v/release/SilvanoGPM/lintel?label=vers%C3%A3o"></a>
  <img alt="Windows 11" src="https://img.shields.io/badge/Windows-11-0078D4?logo=windows11&logoColor=white">
  <img alt="Feito em Rust" src="https://img.shields.io/badge/feito%20em-Rust-B7410E?logo=rust&logoColor=white">
  <img alt="Licença MIT" src="https://img.shields.io/badge/licen%C3%A7a-MIT-2EA043">
</p>

<p align="center">
  <img src="docs/images/expandida.png" width="560" alt="A ilha expandida com a música tocando, uma sessão do Claude Code e um pomodoro">
</p>

<p align="center">
  <img src="docs/images/compacta.png" width="760" alt="A ilha compacta com a música, hábitos, CPU, timer e Claude">
</p>

## Por que o Lintel

- **Fora do caminho.** A ilha fica escondida no topo da tela e cresce quando o mouse encosta lá ou quando algo pede a sua atenção. Em tela cheia, ela some.
- **Tudo num lugar só.** Música, medidores do sistema, timer, hábitos e lembretes ficam a um movimento do mouse, sem abrir janela nenhuma.
- **Feito para quem programa.** Avisa quando o Claude Code pede permissão ou termina uma tarefa, mostra a branch e as mudanças do projeto em foco e lista as portas abertas, no Windows e no WSL.
- **Uma paleta de comandos.** Um atalho abre uma busca no topo da tela para comandos, apps, configurações do Windows e contas rápidas.
- **Leve e nativo.** Feito em Rust sobre o compositor do próprio Windows, sem Electron nem navegador embutido. Cada plugin é um programa separado: o que você desliga não roda.
- **Do seu jeito.** 19 temas prontos (Dracula, Nord, Tokyo Night, GitHub Light…), um editor com cores, fonte, cantos, borda e gradiente, e temas para importar e exportar.
- **Extensível.** Qualquer linguagem que leia e escreva JSON serve para criar um plugin.
- **Sem conta e sem telemetria.** Não há cadastro e nada sobre você é enviado. Só falam com a internet: o anel de uso do plano do Claude (ligado de fábrica, com o login do próprio Claude Code), os ícones dos links favoritos, o Notion (se você conectar) e o `git fetch` do projeto (desligado de fábrica). Cada um pode ser desligado.

## Em ação

### Avisos que descem até você

Quando o Claude Code pede permissão, termina uma tarefa ou chega a hora de um hábito, a ilha desce sozinha, com botões para resolver ali mesmo.

<p align="center">
  <img src="docs/images/aviso-claude.png" width="600" alt="Aviso do Claude Code pedindo permissão">
  <br>
  <img src="docs/images/aviso-habito.png" width="600" alt="Lembrete de hábito com os botões +1, adiar e fechar">
</p>

### Paleta de comandos

Busque comandos dos plugins, apps instalados, páginas das Configurações do Windows ou faça uma conta. Tudo pelo teclado.

<p align="center">
  <img src="docs/images/paleta.png" width="500" alt="Paleta de comandos buscando o pomodoro">
  <img src="docs/images/paleta-calculadora.png" width="500" alt="Paleta de comandos calculando uma conta">
</p>

### O seu projeto e o seu PC

O projeto aberto no VS Code, Cursor, Zed ou Explorer aparece com as tecnologias dele, a branch, os commits sem push e as mudanças, com botões para abrir no editor, no terminal ou no GitHub. Embaixo, CPU, memória, GPU, rede e disco.

<p align="center">
  <img src="docs/images/projeto-e-sistema.png" width="560" alt="Projeto em foco com branch e mudanças, e medidores do sistema">
</p>

### Hábitos

Lembretes na hora certa, progresso do dia na ilha e um painel com sequências, heatmap e os motivos dos dias que não deram.

<p align="center">
  <img src="docs/images/habitos-ilha.png" width="480" alt="Hábitos de hoje na ilha expandida">
  <img src="docs/images/habitos-painel.png" width="480" alt="Painel de hábitos com gráficos e heatmap">
</p>

### Temas

<p align="center">
  <img src="docs/images/temas.png" alt="A ilha nos temas Dracula, GitHub Light, Nord e Catppuccin Latte">
</p>

Escolha um dos 19 prontos ou crie o seu: 15 cores, fundo em gradiente, fonte, cantos, borda e "orelhas". [Mais sobre temas](docs/temas.md).

## Plugins

Tudo o que aparece na ilha vem de plugins. Os 12 abaixo vêm com o Lintel; ligue só os que quiser.

| | Plugin | O que faz |
|:---:|---|---|
| <img src="plugins/media/logo.svg" width="36" alt=""> | **Mídia** | Música e vídeo tocando (Spotify, navegadores, qualquer player do Windows), com capa, progresso e controles. Um clique leva ao player ou à aba do navegador. |
| <img src="plugins/sysmon/logo.svg" width="36" alt=""> | **Recursos do sistema** | CPU, RAM, GPU, rede, disco e bateria em anéis que mudam de cor conforme enchem. Avisa do carregador e da bateria fraca. |
| <img src="plugins/claude/logo.svg" width="36" alt=""> | **Claude Code** | Avisa quando o Claude pede permissão, espera você ou termina; lista as sessões e leva ao terminal certo, até a aba. Funciona no WSL. |
| <img src="plugins/dev/logo.svg" width="36" alt=""> | **Desenvolvimento** | Projeto em foco com logos das techs, branch, mudanças e commits sem push; portas e processos de dev para abrir ou encerrar. |
| <img src="plugins/timer/logo.svg" width="36" alt=""> | **Timer** | Timer, pomodoro e cronômetro, com o tempo na ilha compacta. Na paleta, "Timer 10m chá" já começa. |
| <img src="plugins/habits/logo.svg" width="36" alt=""> | **Hábitos** | Hábitos com dias da semana, metas e lembretes com som; adiar, "não vou fazer" com motivo e um painel com gráficos. |
| <img src="plugins/clipboard/logo.svg" width="36" alt=""> | **Área de transferência** | Histórico de textos e imagens com busca e prévia; cores, números e caminhos podem ser copiados em outros formatos. |
| <img src="plugins/favorites/logo.svg" width="36" alt=""> | **Favoritos** | Pastas (Windows e WSL) para abrir no Explorer, VS Code, Zed, Cursor ou Terminal, e links com o ícone do site. |
| <img src="plugins/scripts/logo.svg" width="36" alt=""> | **Scripts** | Rode `.bat`, `.cmd`, `.ps1` e `.exe` pela paleta ou por botões na ilha, com aviso ao terminar. Importa scripts do Raycast. |
| <img src="plugins/privacy/logo.svg" width="36" alt=""> | **Câmera e microfone** | Um pontinho na ilha enquanto algum app usa a câmera ou o microfone, e quais apps são. |
| <img src="plugins/cleanup/logo.svg" width="36" alt=""> | **Limpeza** | Explorador de espaço em disco e limpeza de temporários, `node_modules` e builds parados e Docker/WSL. |
| <img src="plugins/notion/logo.svg" width="36" alt=""> | **Notion** | Lembretes a partir de um banco do Notion e "Inserir TODO rápido" pela paleta. |

Detalhes de cada um em [docs/plugins.md](docs/plugins.md). Quer criar o seu? Veja [Criar plugins](docs/criar-plugins.md).

## Instalação

**Requisitos:** Windows 11, 64 bits.

**Pelo PowerShell.** Cole no PowerShell (não precisa ser como administrador):

```powershell
irm https://raw.githubusercontent.com/SilvanoGPM/lintel/main/scripts/get.ps1 | iex
```

Ele baixa a versão mais recente, confere o código SHA-256 do arquivo, instala e abre o Lintel. Para atualizar, rode de novo.

**Pelo instalador.** Baixe o `Lintel-Setup-<versão>.exe` na [página da última versão](https://github.com/SilvanoGPM/lintel/releases/latest) e rode. Ele também não pede administrador. Na mesma página há uma versão portátil em `.zip`.

Os dois instalam em `%LOCALAPPDATA%\Programs\Lintel`, criam o atalho no Menu Iniciar e ligam o "Iniciar com o Windows" (dá para desligar no instalador ou nas configurações).

<details>
<summary>Instalar a partir do código</summary>

Com o [Rust](https://rustup.rs) instalado:

```powershell
git clone https://github.com/SilvanoGPM/lintel
cd lintel
powershell -ExecutionPolicy Bypass -File scripts\install.ps1
```

O script compila, instala no mesmo lugar e abre o Lintel. Para atualizar, rode de novo. Mais em [Desenvolvimento](docs/desenvolvimento.md).
</details>

## Primeiros passos

1. **Encoste o mouse no topo da tela.** A ilha aparece; clique para expandir.
2. **Win+Backspace** abre e fecha a ilha expandida, e **Win+Shift+F12** abre a paleta de comandos. Os dois podem ser trocados (até pela tecla Win sozinha).
3. **Configurações:** pelo ícone na bandeja, pela engrenagem da ilha ou pela paleta. Lá você liga os plugins, escolhe o tema e ajusta onde e quando a ilha aparece.
4. **Usa o Claude Code?** Em Configurações › Plugins › Claude Code, clique em "Instalar" para receber os avisos.

Mais em [Usando o Lintel](docs/uso.md).

## Perguntas frequentes

<details>
<summary>O Windows disse que protegeu o computador ao abrir o instalador</summary>

O instalador ainda não tem assinatura digital, e o SmartScreen avisa sobre programas que ele ainda não conhece. Clique em **Mais informações › Executar assim mesmo**. O código está todo aqui, e cada versão é compilada pelo GitHub Actions a partir dele, com os códigos SHA-256 publicados junto.
</details>

<details>
<summary>Quanto de memória ele usa?</summary>

Cada plugin é um processo separado, e a maioria fica entre 1 e 4 MB. Com os 12 ligados, o total fica por volta de 90 MB. Os plugins que você desliga não rodam, e a CPU fica praticamente em zero com a ilha parada.
</details>

<details>
<summary>Funciona no Windows 10?</summary>

Não foi testado. O Lintel usa recursos do Windows 11 (cantos, material Mica e ícones Segoe Fluent).
</details>

<details>
<summary>Onde ficam as minhas configurações? Como desinstalar?</summary>

Em `%APPDATA%\Lintel`: configurações, temas e dados dos plugins, que passam intactos por atualizações. Para atualizar, rode o comando do PowerShell de novo ou o instalador da versão nova. Para desinstalar, use **Configurações do Windows › Aplicativos instalados › Lintel › Desinstalar**, que também tira os hooks do Claude Code. As suas configurações ficam, a não ser que você apague essa pasta.
</details>

## Documentação

[Uso](docs/uso.md) · [Plugins](docs/plugins.md) · [Temas](docs/temas.md) · [Configurações](docs/configuracoes.md) · [Linha de comando](docs/linha-de-comando.md) · [Criar plugins](docs/criar-plugins.md) · [Desenvolvimento](docs/desenvolvimento.md)

## Licença

[MIT](LICENSE).
