# Dynamic Island para Windows (protótipo)

Um "notch" preto colado no topo da tela, centralizado, por cima dos outros apps, com cantos côncavos ("orelhas") ligando-o à borda da tela. Ele fica escondido e cresce a partir do topo quando o mouse encosta lá. Mostra a mídia tocando no momento (Spotify, navegadores e qualquer player que publique nos controles de mídia do Windows).

- **Stack:** Rust + `Windows.UI.Composition` (Visual Layer) + Direct2D/DirectWrite + WIC, com a crate `windows`.
- **Leve:** ~6 MB no Gerenciador de Tarefas (working set privado), executável de ~240 KB e CPU praticamente zero parada.
- **Animações:** molas físicas amostradas em keyframes. Rodam no compositor (DWM), fora da thread do app.
- **Visual:** preto sólido com bordas suavizadas (antialiasing) e orelhas sem emenda. Blur real do que está atrás (`HostBackdropBrush`) é opcional, via `ISLAND_BACKDROP=host`.

## Rodar

```powershell
cargo run --release
```

- Encoste o mouse no topo da tela (no centro): o notch cresce a partir da borda. Tire o mouse e ele recolhe.
- Clique no notch para expandir. Com ele expandido, os botões ⏮ ⏯ ⏭ controlam a mídia.
- **Win+Backspace** abre/fecha a ilha expandida de qualquer lugar. Se ninguém passar o mouse nela, fecha sozinha em 5 s ou quando você trocar de app.
- **Botão direito** na ilha fecha o app (ainda não há ícone na bandeja).
- A ilha some sozinha quando há um app em tela cheia (vídeo, jogo, apresentação).

### Player de teste

Para testar sem Spotify/navegador, há um player falso. Ele toca qualquer áudio (pode ser um WAV silencioso) e publica título, artista e capa:

```powershell
cargo run --release --example fake_player -- C:\caminho\audio.wav C:\caminho\capa.png "Título" "Artista" 120
```

### Variáveis de ambiente (ajuste/diagnóstico)

| Variável | Efeito |
|---|---|
| `ISLAND_HOTKEY="Ctrl+Alt+I"` | Troca o atalho (`Win`, `Ctrl`, `Alt`, `Shift` + letra, dígito, `F1`–`F24`, `Space`, `Backspace`...). `none` desliga. |
| `ISLAND_REVEAL_ON_HOVER=0` | O mouse no topo não faz a ilha descer (só o atalho). |
| `ISLAND_BACKDROP=host` | Liga o blur do que está atrás da ilha (padrão: desligado, preto sólido). |
| `ISLAND_TINT=0..255` | Opacidade do preto (padrão 255; com blur, 240). Menor = mais "vidro". As orelhas não recebem blur (limitação da Composition), então valores baixos deixam uma diferença entre elas e o corpo. |
| `ISLAND_D3D=hardware` | Usa a GPU para desenhar as superfícies. O padrão é WARP (CPU): com a GPU, o driver carrega uns 50 MB a mais no processo. As animações rodam no DWM em qualquer caso. |

## Estrutura

```
src/main.rs            bootstrap: DPI, RoInitialize, DispatcherQueue
src/config.rs          preferências (padrões + overrides por ambiente; base da futura tela de config)
src/window.rs          HWND, estados escondida/compacta/expandida, região clicável, atalho, tela cheia
src/compositor.rs      DesktopWindowTarget + helpers de animação (molas, tweens)
src/render.rs          D3D11 (WARP) → D2D → CompositionGraphicsDevice; texto e imagens
src/island.rs          o notch: corpo + orelhas, material, molas, estados escondido/compacto/expandido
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
