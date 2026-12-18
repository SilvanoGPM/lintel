# Dynamic Island para Windows (protótipo)

Um "notch" preto colado no topo da tela, centralizado, por cima dos outros apps, com cantos côncavos ("orelhas") ligando-o à borda da tela. Ele fica escondido e cresce a partir do topo quando o mouse encosta lá. Mostra a mídia tocando no momento (Spotify, navegadores e qualquer player que publique nos controles de mídia do Windows).

- **Stack:** Rust + `Windows.UI.Composition` (Visual Layer) + Direct2D/DirectWrite + WIC, com a crate `windows`.
- **Leve:** ~8 MB de working set privado (coluna "Memória" do Gerenciador de Tarefas), CPU praticamente zero parada. A janela de configurações soma ~3,5 MB enquanto está aberta e devolve quase tudo ao fechar.
- **Animações:** molas físicas amostradas em keyframes. Rodam no compositor (DWM), fora da thread do app.
- **Visual:** preto sólido com bordas suavizadas (antialiasing) e orelhas sem emenda. Opacidade e blur do que está atrás (`HostBackdropBrush`) são ajustáveis nas configurações.

## Rodar

```powershell
cargo run --release
```

- Encoste o mouse no topo da tela (no centro): o notch cresce a partir da borda. Tire o mouse e ele recolhe.
- Clique no notch para expandir. Com ele expandido, os botões ⏮ ⏯ ⏭ controlam a mídia.
- **Win+Backspace** (padrão, configurável) abre/fecha a ilha expandida de qualquer lugar. Se ninguém passar o mouse nela, fecha sozinha em 5 s ou quando você trocar de app.
- **Ícone na bandeja:** clique abre/fecha a ilha; o menu tem "Abrir ilha", "Configurações…", "Iniciar com o Windows" e "Sair". No Windows 11 ele começa no menu de ícones ocultos (setinha "^"); arraste-o para a barra para deixá-lo sempre visível.
- **Botão direito** na ilha abre o mesmo menu.
- A ilha some sozinha quando há um app em tela cheia (vídeo, jogo, apresentação).

### Configurações

"Configurações…" no menu (bandeja ou botão direito na ilha), ou `dynamic-island.exe --settings` (aceita `--settings=posicao`, `=aparencia`, `=atalho`...). Tudo vale na hora; não há "Salvar". O arquivo fica em `%APPDATA%\dynamic-island\config.toml` e pode ser editado à mão (linhas inválidas voltam ao padrão sem afetar as outras).

| Página | Opções |
|---|---|
| Geral | Iniciar com o Windows, esconder em tela cheia, abrir a pasta do arquivo, restaurar padrões |
| Aparecer | Aparecer ao encostar no topo, atraso para aparecer, área de ativação (só a ilha / borda inteira / largura personalizada), atraso para esconder |
| Comportamento | Expandir ao parar o mouse em cima (+ atraso), clique na ilha compacta (expandir / tocar-pausar), sempre visível, visível enquanto toca mídia |
| Atalho | Gravar a combinação (avisa se outro programa já a usa), alternar ou só abrir, abrir expandida ou compacta, fechar sozinha após N s |
| Posição | Monitor (principal / seguir o mouse / um específico), posição horizontal livre, centralizar. Com a página aberta, a ilha fica à vista e pode ser **arrastada** no topo da tela |
| Aparência | Tamanho, opacidade, blur do fundo, velocidade das animações (suave / padrão / rápida / desligadas) |

### Player de teste

Para testar sem Spotify/navegador, há um player falso. Ele toca qualquer áudio (pode ser um WAV silencioso) e publica título, artista e capa:

```powershell
cargo run --release --example fake_player -- C:\caminho\audio.wav C:\caminho\capa.png "Título" "Artista" 120
```

### Variáveis de ambiente (ajuste/diagnóstico)

| Variável | Efeito |
|---|---|
| `ISLAND_CONFIG=C:\caminho\teste.toml` | Usa outro arquivo de configurações (testes). |
| `ISLAND_SETTINGS_AT=x,y` | Abre a janela de configurações nessa posição (capturas de teste fora da tela). |
| `ISLAND_TEST_NOACTIVATE=1` | Abre as configurações sem ativar a janela (testes automatizados não roubam o foco). |
| `ISLAND_D3D=hardware` | Usa a GPU para desenhar as superfícies. O padrão é WARP (CPU): com a GPU, o driver carrega uns 50 MB a mais no processo. As animações rodam no DWM em qualquer caso. |

## Estrutura

```
src/main.rs            bootstrap: DPI, RoInitialize, DispatcherQueue
src/config.rs          preferências: estrutura, limites e o arquivo config.toml (leitura tolerante, escrita atômica)
src/settings.rs        janela de configurações (Mica + controles próprios em Direct2D, gravador de atalho)
src/window.rs          HWND, estados escondida/compacta/expandida, região clicável, atalho, tela cheia
src/compositor.rs      DesktopWindowTarget + helpers de animação (molas, tweens)
src/render.rs          D3D11 (WARP) → D2D → CompositionGraphicsDevice; texto e imagens
src/island.rs          o notch: corpo + orelhas, material, molas, estados escondido/compacto/expandido
src/tray.rs            ícone na bandeja, menu e "Iniciar com o Windows" (HKCU\...\Run)
src/widgets/mod.rs     trait Widget (extensões da ilha)
src/widgets/media.rs   widget de mídia (GlobalSystemMediaTransportControls)
examples/fake_player.rs  player de teste
```

### Como criar um widget novo

Implemente a trait `Widget` (`src/widgets/mod.rs`) e adicione o widget ao vetor em `window::run`:
- `mount` cria os visuals.
- `layout` posiciona o conteúdo nos estados compacto/expandido.
- `click` trata os cliques.
- `update` é chamado quando uma thread sua posta `WM_WIDGET`.
- `compact_width` diz quanto espaço o widget precisa na pílula compacta.
