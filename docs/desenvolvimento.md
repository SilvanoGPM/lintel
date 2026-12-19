# Desenvolvimento

## Stack

- **Rust** com a crate `windows`: `Windows.UI.Composition` para a ilha e as animações, Direct2D/DirectWrite para desenhar, WIC para imagens.
- **Animações:** molas físicas que rodam no compositor (DWM), fora da thread do app.
- **Plugins:** programas separados que conversam por JSON em stdin/stdout, num Job Object (fechando o Lintel, eles fecham juntos). Veja [Criar plugins](criar-plugins.md).
- Sem runtime extra: nada de .NET, Electron ou navegador embutido.

## Compilar e rodar

```powershell
cargo build --release      # compila o Lintel e os plugins (workspace)
.\target\release\lintel.exe
cargo test                 # testes de todo o workspace
```

Só roda um Lintel por vez: com o instalado aberto, uma segunda chamada só repassa o pedido a ele. Feche o instalado antes de testar uma build (bandeja › Sair, ou `lintel.exe --quit`), ou use uma instância separada com `ISLAND_INSTANCE` (abaixo).

## Instalar a partir do código

```powershell
powershell -ExecutionPolicy Bypass -File scripts\install.ps1
```

O script compila o release, fecha o Lintel que estiver rodando e copia o Lintel e os plugins para `%LOCALAPPDATA%\Programs\Lintel`. Também:

- cria o atalho no Menu Iniciar;
- registra em **Aplicativos instalados**, com "Desinstalar";
- liga o "Iniciar com o Windows" (numa atualização, só corrige o caminho se já estiver ligado);
- aponta os hooks do Claude Code para o Lintel instalado;
- abre o Lintel.

Para atualizar, rode de novo. `-NoBuild` instala o que já está em `target\release`; `-NoStart` não abre o Lintel no fim.

Para desinstalar, use "Desinstalar" em Aplicativos instalados ou rode `uninstall.ps1` da pasta de instalação; com `-RemoveData`, apaga também `%APPDATA%\Lintel`.

> No Git Bash (inclusive no `!` do Claude Code), use `scripts/install.ps1`, com barra normal: lá a `\` é um caractere de escape.

O `install.ps1` e o instalador `.exe` usam a mesma pasta e o mesmo registro em Aplicativos instalados: um atualiza o que o outro instalou.

## Publicar uma versão

1. Suba a versão em `Cargo.toml` (`[package] version`) e faça o commit.
2. Crie e envie a tag com a mesma versão:

   ```powershell
   git tag v0.2.0
   git push origin main v0.2.0
   ```

O workflow **Release** (`.github/workflows/release.yml`) confere se a tag bate com o `Cargo.toml`, roda os testes, compila e publica a release com:

| Arquivo | O que é |
| --- | --- |
| `Lintel-Setup-<versão>.exe` | Instalador (Inno Setup, `installer/lintel.iss`), só para o usuário, sem administrador. |
| `Lintel-<versão>-x64.zip` | Versão portátil. |
| `SHA256SUMS.txt` | Códigos SHA-256, conferidos pelo `scripts/get.ps1`. |

O `scripts/get.ps1` (o `irm … | iex` do README) sempre pega a última release. Rodando o workflow à mão (Actions › Release › Run workflow), ele só gera os pacotes como artefatos, sem publicar nada.

Para montar os pacotes na sua máquina, compile o release e rode `scripts\package.ps1 -Version 0.2.0` (o `.exe` precisa do [Inno Setup 6](https://jrsoftware.org/isinfo.php); sem ele, sai só o `.zip`). O resultado fica em `dist\`.

O workflow **CI** compila e roda os testes a cada push na `main` e em pull requests.

## Variáveis de ambiente (testes e diagnóstico)

| Variável | Efeito |
|---|---|
| `ISLAND_INSTANCE=nome` | Roda uma instância separada (outra janela, outro canal da linha de comando). |
| `ISLAND_CONFIG=C:\caminho\teste.toml` | Usa outro arquivo de configurações. Plugins, dados e logs ficam na pasta dele (testes isolados). |
| `ISLAND_TEST_NOACTIVATE=1` | Paleta e configurações abrem sem roubar o foco (testes automatizados). |
| `ISLAND_TEST_SETTINGS_FG=1` | Trata as configurações como janela em primeiro plano (para testar a ilha escondida por baixo delas sem tirar o foco). |
| `ISLAND_SETTINGS_AT=x,y` | Abre as configurações nessa posição. |
| `ISLAND_D3D=hardware` | Desenha com a GPU (o padrão, WARP, gasta ~50 MB a menos). |
| `ISLAND_DEV_FOCUS=<pasta>` | Desenvolvimento: fixa o projeto em foco. |
| `ISLAND_FAKE_BATTERY=<arquivo>` | Recursos do sistema: simula a bateria (conteúdo "percentual,tomada", ex.: `15,0`). |
| `ISLAND_HABITS_NOW=2026-12-19T15:59` | Hábitos: relógio falso (começa nessa hora e anda normalmente), para ver lembretes sem esperar. |
| `ISLAND_HABITS_DEMO=1` | Hábitos: com os dados vazios, cria 6 hábitos de exemplo com 150 dias de histórico. |
| `ISLAND_HABITS_AT=x,y` | Hábitos: abre as janelas Hoje e painel nessa posição (ex.: fora da tela). |
| `ISLAND_HABITS_PRESENT=1` | Hábitos: considera o usuário presente (testa a janela Hoje do começo do dia sem mexer no PC). |

Com o plugin Hábitos, `--action=habits:snapshot --value=C:\pasta` desenha cada tela (Hoje, visão geral, cada hábito, editor) em PNG, sem abrir janela.

## Player de teste

Publica uma música nos controles de mídia do Windows, para testar o plugin Mídia sem depender do Spotify ou do navegador (o áudio pode ser silencioso):

```powershell
cargo run --release --example fake_player -- C:\caminho\audio.wav C:\caminho\capa.png "Título" "Artista" 120
```

## Estrutura

```
src/main.rs         bootstrap: DPI, COM/WinRT, DispatcherQueue, instância única
src/window.rs       janela da ilha, estados, região clicável, atalhos, tela cheia, avisos, roteamento de ações
src/island.rs       o notch: corpo + orelhas, material, borda, gradiente, molas
src/scene.rs        desenha os nós de UI dos plugins (layout, animações, cliques)
src/theme.rs        temas: cores, forma, fonte, prontos, importar/exportar
src/plugins.rs      host de plugins: descoberta, processos, Job Object, protocolo, reinício, instalação
src/palette.rs      paleta de comandos (busca, apps, Configurações do Windows, calculadora)
src/settings.rs     janela de configurações (núcleo + páginas geradas dos manifestos)
src/ipc.rs          linha de comando para a instância que está rodando
src/config.rs       config.toml e pasta de dados
src/tray.rs         ícone na bandeja e "Iniciar com o Windows"
src/tooltip.rs      dicas
src/compositor.rs   molas e helpers do compositor
src/render.rs       D3D11 → D2D → superfícies de composição; texto e imagens
src/textedit.rs     caixa de texto (paleta e configurações)
crates/island-sdk/  SDK dos plugins (protocolo, nós de UI, loop de eventos)
crates/island-http/ cliente HTTP mínimo (WinHTTP) para os plugins
crates/island-ui/   peças de interface nativa para plugins com janela própria
plugins/*/          plugins embutidos
examples/           player de teste
scripts/            instalar, desinstalar, get.ps1 (instalação pela web) e package.ps1 (pacotes)
installer/          instalador .exe (Inno Setup)
assets/             ícone do Lintel
.github/workflows/  CI e publicação das versões
```
