//! SDK dos plugins da Dynamic Island.
//!
//! A ilha é um "microkernel": desenha o notch, a paleta de comandos e as configurações, e
//! delega todo o conteúdo a plugins. Um plugin é um processo separado (qualquer linguagem)
//! que conversa com a ilha por JSON, uma mensagem por linha:
//!
//! - **ilha → plugin** (stdin): [`HostMsg`] — inicialização, configurações, ações (cliques,
//!   comandos da paleta), estado da ilha e mensagens externas (`dynamic-island.exe --send`).
//! - **plugin → ilha** (stdout): [`PluginMsg`] — a interface declarativa ([`View`]), os
//!   comandos da paleta, alertas e o próprio status.
//!
//! O plugin descreve **o que** mostrar com [`Node`]s; a ilha desenha e anima (no compositor
//! do Windows), então nenhum plugin precisa saber de DirectX ou de animações.
//!
//! Este crate traz os tipos do protocolo (compartilhados com a ilha) e um runtime mínimo
//! ([`run`]) para escrever plugins em Rust.

use std::io::{BufRead, Write};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
pub use serde_json::{json, Map, Value};

/// Versão do protocolo.
pub const API_VERSION: u32 = 1;

// =============================================================================================
// Manifesto
// =============================================================================================

/// `plugin.json`: identidade do plugin, como iniciá-lo e o esquema das configurações (a
/// ilha gera a página de configurações a partir dele).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub author: String,
    /// Executável (relativo à pasta do manifesto ou, para plugins que vêm com a ilha, à
    /// pasta do `dynamic-island.exe`).
    pub main: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Glifo da Segoe Fluent Icons (ex.: "E9D9") mostrado nas configurações e na paleta.
    #[serde(default)]
    pub icon: String,
    /// Logo colorido (arquivo .svg relativo à pasta do plugin) mostrado nas configurações.
    /// Sem logo, as configurações usam o `icon`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub logo: String,
    #[serde(default)]
    pub settings: Vec<SettingDef>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SettingDef {
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(flatten)]
    pub kind: SettingKind,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SettingOption {
    pub value: String,
    pub label: String,
    /// Submenu onde a opção aparece (as do mesmo grupo ficam juntas, depois das sem grupo).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Contexto curto: à direita no menu e depois do nome no campo ("Cards · Projeto X").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Com `filter_by` no `Select`: a opção só aparece quando aquele campo vale isto (vazio
    /// lá = mostra todas).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

impl SettingOption {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self { value: value.into(), label: label.into(), group: None, detail: None, scope: None }
    }

    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    /// Nome com o contexto, como aparece no campo escolhido.
    pub fn full_label(&self) -> String {
        match &self.detail {
            Some(d) if !d.is_empty() => format!("{} · {d}", self.label),
            _ => self.label.clone(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SettingKind {
    Toggle {
        #[serde(default)]
        default: bool,
    },
    Slider {
        min: f64,
        max: f64,
        #[serde(default = "one")]
        step: f64,
        default: f64,
        /// Sufixo do valor (ex.: " s", "%").
        #[serde(default)]
        unit: String,
        /// Rótulo quando o valor é o mínimo (ex.: "Nunca").
        #[serde(default)]
        min_label: Option<String>,
    },
    /// Uma opção entre poucas (botões segmentados).
    Choice {
        options: Vec<SettingOption>,
        default: String,
    },
    /// Várias opções (chips liga/desliga).
    Multi {
        options: Vec<SettingOption>,
        #[serde(default)]
        default: Vec<String>,
    },
    Text {
        #[serde(default)]
        default: String,
        #[serde(default)]
        placeholder: String,
    },
    /// Texto com botão "Procurar…" (arquivo ou pasta).
    Path {
        #[serde(default)]
        default: String,
        #[serde(default)]
        folder: bool,
        /// Filtro do seletor de arquivos, ex.: "Scripts|*.bat;*.cmd;*.ps1".
        #[serde(default)]
        filter: Option<String>,
    },
    /// Lista de itens editáveis (cada item é um objeto com `fields`).
    List {
        fields: Vec<SettingDef>,
        /// Campo usado como título de cada item na lista.
        item_title: String,
        #[serde(default)]
        item_subtitle: Option<String>,
        #[serde(default = "default_add_label")]
        add_label: String,
        /// "Adicionar" abre um seletor e preenche este campo (`Path`) do item novo.
        #[serde(default)]
        add_pick: Option<String>,
    },
    /// Uma opção numa lista possivelmente longa (menu suspenso). As opções podem vir do
    /// manifesto ou do plugin em tempo real ([`PluginMsg::Options`]).
    Select {
        #[serde(default)]
        options: Vec<SettingOption>,
        #[serde(default)]
        default: String,
        /// Texto quando nada está escolhido.
        #[serde(default)]
        placeholder: String,
        /// Chave de outro campo (no mesmo item, numa lista): só aparecem as opções com
        /// `scope` igual ao valor dele (ex.: os campos do banco escolhido ao lado).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filter_by: Option<String>,
    },
    /// Botão que manda `Action { id: key }` ao plugin. Com `pick`, abre antes um seletor e
    /// manda o caminho escolhido em `value`.
    Button {
        label: String,
        #[serde(default)]
        pick: Option<String>,
    },
    /// Atalho de teclado global para um comando do plugin (valor: "Win+V", "" = nenhum). A
    /// ilha registra e grava o atalho (na página do plugin e na de Atalhos); ao apertar, abre
    /// o comando na paleta (com sublista ou texto) ou o executa. Combinações com Win que o
    /// Windows reserva (como Win+V) também valem: a ilha as captura antes dele.
    Hotkey {
        command: String,
        #[serde(default)]
        default: String,
    },
}

fn one() -> f64 {
    1.0
}

fn default_add_label() -> String {
    "Adicionar".into()
}

impl SettingDef {
    /// Valor padrão (JSON) desta configuração.
    pub fn default_value(&self) -> Value {
        match &self.kind {
            SettingKind::Toggle { default } => json!(default),
            SettingKind::Slider { default, .. } => json!(default),
            SettingKind::Choice { default, .. } | SettingKind::Select { default, .. } => json!(default),
            SettingKind::Multi { default, .. } => json!(default),
            SettingKind::Text { default, .. } | SettingKind::Path { default, .. } | SettingKind::Hotkey { default, .. } => {
                json!(default)
            }
            SettingKind::List { .. } => json!([]),
            SettingKind::Button { .. } => Value::Null,
        }
    }
}

impl Manifest {
    /// Objeto com o valor padrão de cada configuração.
    pub fn default_settings(&self) -> Map<String, Value> {
        self.settings
            .iter()
            .filter(|d| !matches!(d.kind, SettingKind::Button { .. }))
            .map(|d| (d.key.clone(), d.default_value()))
            .collect()
    }
}

// =============================================================================================
// Mensagens
// =============================================================================================

/// Estado visível da ilha (para o plugin decidir, por ex., quando amostrar dados).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IslandState {
    Hidden,
    Compact,
    Expanded,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostMsg {
    Init {
        api: u32,
        plugin_id: String,
        settings: Value,
        /// Caminho do `dynamic-island.exe` (ex.: para instalar hooks que chamam `--send`).
        host_exe: String,
        /// Pasta de dados da ilha (`%APPDATA%\dynamic-island`).
        data_dir: String,
    },
    /// As configurações do plugin mudaram (objeto completo).
    Settings { settings: Value },
    /// A ilha mudou de estado.
    Island { state: IslandState },
    /// Clique num nó com `action`, comando da paleta, botão das configurações ou clique num
    /// alerta. `value` traz dados extras (ex.: o caminho escolhido num seletor).
    Action {
        id: String,
        #[serde(default)]
        value: Value,
    },
    /// Clique na ilha compacta com a opção "tocar/pausar" (vai ao plugin com `primary`).
    Primary,
    /// Mensagem de fora (`dynamic-island.exe --send <plugin>` com JSON no stdin).
    External { data: Value },
    /// A paleta de comandos abriu (`open: true`) ou fechou. Para plugins com comandos que
    /// envelhecem (ex.: portas em uso) atualizarem a lista só enquanto ela está à vista.
    Palette { open: bool },
    Shutdown,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PluginMsg {
    View(View),
    Commands { items: Vec<Command> },
    Alert(Alert),
    Dismiss { id: String },
    /// Grava valores nas configurações do plugin (mesclados às atuais).
    SetSettings { settings: Value },
    /// Uma linha de status mostrada na página de configurações do plugin.
    Status { text: String },
    /// Opções de uma configuração `Select` (ex.: bancos de dados da conta). `key` é a chave
    /// da configuração ou, num campo de lista, "lista.campo".
    Options { key: String, options: Vec<SettingOption> },
    Log { message: String },
}

/// O que o plugin mostra na ilha. Tudo é opcional: um plugin só de comandos não manda nada.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct View {
    /// Conteúdo da ilha compacta (lados esquerdo e direito do notch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact: Option<Compact>,
    /// Variante para quando outro plugin também mostra algo na ilha compacta (ex.: música
    /// tocando). Sem ela, vale `compact`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_shared: Option<Compact>,
    /// Seção na ilha expandida (as seções dos plugins são empilhadas por prioridade).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<Node>,
    /// Maior = mais perto do topo/centro.
    #[serde(default)]
    pub priority: i32,
    /// Pede a ilha à vista mesmo sem o mouse (com a opção "visível enquanto toca mídia").
    #[serde(default)]
    pub wants_visible: bool,
    /// Tem uma ação principal para o clique na ilha compacta ([`HostMsg::Primary`]).
    #[serde(default)]
    pub primary: bool,
    /// Conteúdo de fundo (ex.: o projeto em foco): na ilha compacta não conta como "outro
    /// plugin" para o `compact_shared` dos demais, e o lado esquerdo dele só aparece quando
    /// nenhum plugin que não seja de fundo tem algo à esquerda (ex.: a música tocando).
    #[serde(default, skip_serializing_if = "is_false")]
    pub ambient: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Compact {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<Node>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub right: Vec<Node>,
}

impl Compact {
    pub fn is_empty(&self) -> bool {
        self.left.is_empty() && self.right.is_empty()
    }
}

/// Item da paleta de comandos.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Command {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subtitle: String,
    /// Glifo (Segoe Fluent Icons) ou emoji.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    /// Pede Enter duas vezes.
    #[serde(default, skip_serializing_if = "is_false")]
    pub confirm: bool,
    /// Recebe um texto: escolhido na paleta, abre um campo com este placeholder, e o Enter
    /// manda `Action { id, value: "<texto>" }`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    /// Com `input`: destinos para escolher depois de digitar (uma linha por opção na paleta,
    /// a primeira selecionada). O Enter manda `value: { "text": "...", "choice": "<value>" }`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<SettingOption>,
    /// Sublista: escolhido na paleta, mostra estes comandos (pesquisáveis) no lugar da busca
    /// (ex.: os itens do histórico da área de transferência). Eles não aparecem na busca geral.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Command>,
    /// Importante para o usuário (ex.: script ou favorito fixado): a paleta o põe à frente.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pinned: bool,
    /// Miniatura no lugar do ícone: caminho de uma imagem (PNG, JPG…).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Imagem maior mostrada abaixo da lista quando o item está selecionado.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// Texto mostrado no painel de prévia (várias linhas) quando não há imagem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_text: Option<String>,
    /// Amostra de cor no lugar do ícone ("#RRGGBB" ou "#RRGGBBAA").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Rótulo à direita na paleta (no lugar do nome do plugin), ex.: "Cor", "Link".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Arquivo que dá para arrastar da paleta para outro app (Explorer, navegador, chat…).
    /// A paleta arrasta uma cópia, então o original nunca é movido.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Nome da cópia arrastada (ex.: "Imagem 2026-12-19 14.32.05.png"); sem ele, o do arquivo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
}

impl Command {
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            subtitle: String::new(),
            icon: String::new(),
            keywords: Vec::new(),
            confirm: false,
            input: None,
            choices: Vec::new(),
            children: Vec::new(),
            pinned: false,
            image: None,
            preview: None,
            preview_text: None,
            color: None,
            tag: None,
            file: None,
            file_name: None,
        }
    }
    pub fn subtitle(mut self, s: impl Into<String>) -> Self {
        self.subtitle = s.into();
        self
    }
    pub fn icon(mut self, s: impl Into<String>) -> Self {
        self.icon = s.into();
        self
    }
    pub fn keywords(mut self, k: &[&str]) -> Self {
        self.keywords = k.iter().map(|s| s.to_string()).collect();
        self
    }
    pub fn confirm(mut self, on: bool) -> Self {
        self.confirm = on;
        self
    }
    pub fn pinned(mut self, on: bool) -> Self {
        self.pinned = on;
        self
    }
    /// Comando que recebe um texto digitado na paleta (placeholder do campo).
    pub fn input(mut self, placeholder: impl Into<String>) -> Self {
        self.input = Some(placeholder.into());
        self
    }
    pub fn image(mut self, path: impl Into<String>) -> Self {
        self.image = Some(path.into());
        self
    }
    /// Arquivo arrastável da paleta (`name` = nome da cópia solta no destino).
    pub fn file(mut self, path: impl Into<String>, name: Option<String>) -> Self {
        self.file = Some(path.into());
        self.file_name = name;
        self
    }
    pub fn preview(mut self, path: impl Into<String>) -> Self {
        self.preview = Some(path.into());
        self
    }
    /// Texto no painel de prévia (quando não há imagem).
    pub fn preview_text(mut self, text: impl Into<String>) -> Self {
        self.preview_text = Some(text.into());
        self
    }
    pub fn color(mut self, color: impl Into<String>) -> Self {
        self.color = Some(color.into());
        self
    }
    pub fn tag(mut self, tag: impl Into<String>) -> Self {
        self.tag = Some(tag.into());
        self
    }
    /// Sublista (ver [`Command::children`]).
    pub fn children(mut self, children: Vec<Command>) -> Self {
        self.children = children;
        self
    }
    /// Destinos do texto (ver [`Command::choices`]).
    pub fn choices(mut self, choices: Vec<SettingOption>) -> Self {
        self.choices = choices;
        self
    }
}

/// Notificação: a ilha aparece sozinha, mostra o alerta e volta ao repouso.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Alert {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
    /// Nó à esquerda (ícone, imagem...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leading: Option<Node>,
    /// Nó à direita (ex.: o logo do app que avisou).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trailing: Option<Node>,
    /// Quanto tempo fica (ms). 0 = até ser dispensado ou clicado.
    #[serde(default = "default_alert_ms")]
    pub duration_ms: u32,
    /// Clique no alerta manda `Action { id: action }`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// Cor de destaque (borda sutil e título), "#RRGGBB".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
}

fn default_alert_ms() -> u32 {
    6000
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(f: &f32) -> bool {
    *f == 0.0
}

// =============================================================================================
// Interface declarativa
// =============================================================================================

/// Um elemento da interface. Medidas em DIPs (pixels a 96 dpi).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Node {
    #[serde(flatten)]
    pub kind: NodeKind,
    /// Identidade estável. Um nó com a mesma `key` na ilha compacta e na expandida vira o
    /// mesmo visual, que "morfa" entre as duas posições (ex.: a capa do álbum).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Clique manda `Action { id: action }` ao plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// Numa linha, divide o espaço que sobra (como `flex-grow`).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub grow: f32,
    /// Dica que aparece quando o mouse para sobre o elemento (pode ter várias linhas).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum TextStyle {
    /// 15 semibold.
    Title,
    /// 13.
    #[default]
    Body,
    /// 11.5, mais apagado.
    Caption,
    /// 12 semibold.
    Label,
    /// 22 semibold.
    Big,
    /// 12, monoespaçada.
    Mono,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ButtonStyle {
    /// Só o ícone/texto; realce ao passar o mouse.
    #[default]
    Plain,
    /// Fundo translúcido.
    Subtle,
    /// Fundo claro, texto escuro.
    Filled,
}

fn d12_rays() -> u8 {
    12
}
fn d16() -> f32 {
    16.0
}
fn d14() -> f32 {
    14.0
}
fn d32() -> f32 {
    32.0
}
fn d40() -> f32 {
    40.0
}
fn d4() -> f32 {
    4.0
}
fn d8() -> f32 {
    8.0
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodeKind {
    /// Filhos lado a lado, centralizados na vertical.
    Row {
        children: Vec<Node>,
        #[serde(default = "d8")]
        gap: f32,
    },
    /// Filhos empilhados; ocupam a largura da coluna.
    Column {
        children: Vec<Node>,
        #[serde(default)]
        gap: f32,
        #[serde(default)]
        align: Align,
    },
    /// Espaço fixo (`size`) ou flexível (`size` = 0).
    Spacer {
        #[serde(default)]
        size: f32,
    },
    Text {
        text: String,
        #[serde(default)]
        style: TextStyle,
        /// "#RRGGBB", "#RRGGBBAA" ou uma cor do tema: "text", "dim", "icon", "accent", "green",
        /// "yellow", "orange", "red", "blue", "purple"… (com alfa opcional: "text:0.6").
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_width: Option<f32>,
        /// Linhas antes do "…" (padrão 1).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lines: Option<u8>,
        #[serde(default)]
        align: Align,
    },
    /// Glifo da Segoe Fluent Icons (código hex como "E768", ou o próprio caractere/emoji).
    Icon {
        glyph: String,
        #[serde(default = "d16")]
        size: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
    },
    /// PNG/JPEG em base64 (`data:` opcional) ou caminho de arquivo.
    Image {
        src: String,
        width: f32,
        height: f32,
        #[serde(default)]
        radius: f32,
        /// Fundo atrás da imagem (ex.: favicons escuros sobre um quadrado claro); com fundo,
        /// a imagem fica um pouco recuada da borda.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        background: Option<String>,
    },
    /// Documento SVG (desenhado pelo Direct2D).
    Svg {
        data: String,
        width: f32,
        height: f32,
    },
    /// Medidor circular. `color` ausente = cor pelo nível (verde → amarelo → vermelho).
    Ring {
        value: f32,
        #[serde(default = "d40")]
        size: f32,
        #[serde(default = "d4")]
        thickness: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        /// Texto dentro do anel.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// Glifo dentro do anel (quando não há `label`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        /// Legenda embaixo.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caption: Option<String>,
    },
    /// Barra de progresso. `rate` (fração por segundo) faz a ilha avançá-la sozinha.
    Progress {
        value: f32,
        #[serde(default)]
        rate: f32,
        #[serde(default = "d4")]
        height: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        /// Arrastável (com um marcador): soltar manda `Action { id: <ação do nó>, value: 0.0..1.0 }`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        seekable: bool,
    },
    /// Barrinhas animadas de "tocando".
    Equalizer {
        playing: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(default = "d14")]
        height: f32,
    },
    Button {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default = "d32")]
        size: f32,
        #[serde(default)]
        style: ButtonStyle,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
    },
    /// Arco girando (trabalhando...).
    Spinner {
        #[serde(default = "d16")]
        size: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
    },
    /// Logo em raios ("faísca", como o do Claude). `animated` = as pontas crescem e encolhem
    /// numa onda que gira em volta (trabalhando...). Animado pelo compositor, sem CPU.
    Burst {
        #[serde(default = "d16")]
        size: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(default = "d12_rays")]
        rays: u8,
        #[serde(default, skip_serializing_if = "is_false")]
        animated: bool,
        /// O logo inteiro pisca (ex.: "esperando você").
        #[serde(default, skip_serializing_if = "is_false")]
        blink: bool,
    },
    /// Bolinha de status; `pulse` = pulsando.
    Dot {
        #[serde(default = "d8")]
        size: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(default)]
        pulse: bool,
    },
}

/// Construtores curtos para montar a interface.
pub mod ui {
    use super::*;

    pub fn node(kind: NodeKind) -> Node {
        Node { kind, key: None, action: None, grow: 0.0, tooltip: None }
    }

    impl Node {
        pub fn key(mut self, key: impl Into<String>) -> Self {
            self.key = Some(key.into());
            self
        }
        pub fn action(mut self, action: impl Into<String>) -> Self {
            self.action = Some(action.into());
            self
        }
        pub fn grow(mut self, grow: f32) -> Self {
            self.grow = grow;
            self
        }
        pub fn tooltip(mut self, text: impl Into<String>) -> Self {
            self.tooltip = Some(text.into());
            self
        }
    }

    pub fn row(children: Vec<Node>) -> Node {
        node(NodeKind::Row { children, gap: 8.0 })
    }
    pub fn row_gap(gap: f32, children: Vec<Node>) -> Node {
        node(NodeKind::Row { children, gap })
    }
    pub fn column(gap: f32, children: Vec<Node>) -> Node {
        node(NodeKind::Column { children, gap, align: Align::Start })
    }
    pub fn column_centered(gap: f32, children: Vec<Node>) -> Node {
        node(NodeKind::Column { children, gap, align: Align::Center })
    }
    pub fn spacer() -> Node {
        node(NodeKind::Spacer { size: 0.0 }).grow(1.0)
    }
    pub fn gap(size: f32) -> Node {
        node(NodeKind::Spacer { size })
    }
    pub fn text(text: impl Into<String>, style: TextStyle) -> Node {
        node(NodeKind::Text { text: text.into(), style, color: None, max_width: None, lines: None, align: Align::Start })
    }
    pub fn text_color(text: impl Into<String>, style: TextStyle, color: &str) -> Node {
        node(NodeKind::Text {
            text: text.into(),
            style,
            color: Some(color.into()),
            max_width: None,
            lines: None,
            align: Align::Start,
        })
    }
    pub fn icon(glyph: &str, size: f32, color: Option<&str>) -> Node {
        node(NodeKind::Icon { glyph: glyph.into(), size, color: color.map(Into::into) })
    }
    pub fn image(src: String, width: f32, height: f32, radius: f32) -> Node {
        node(NodeKind::Image { src, width, height, radius, background: None })
    }
    /// Imagem sobre um fundo (`#RRGGBB[AA]`), recuada da borda: bom para ícones de sites.
    pub fn image_on(src: String, size: f32, radius: f32, background: &str) -> Node {
        node(NodeKind::Image { src, width: size, height: size, radius, background: Some(background.into()) })
    }
    pub fn svg(data: impl Into<String>, width: f32, height: f32) -> Node {
        node(NodeKind::Svg { data: data.into(), width, height })
    }
    pub fn button(icon: &str, size: f32, action: &str) -> Node {
        node(NodeKind::Button { icon: Some(icon.into()), text: None, size, style: ButtonStyle::Plain, color: None })
            .action(action)
    }
    pub fn text_button(text: &str, icon: Option<&str>, action: &str) -> Node {
        node(NodeKind::Button {
            icon: icon.map(Into::into),
            text: Some(text.into()),
            size: 30.0,
            style: ButtonStyle::Subtle,
            color: None,
        })
        .action(action)
    }
    pub fn spinner(size: f32, color: Option<&str>) -> Node {
        node(NodeKind::Spinner { size, color: color.map(Into::into) })
    }
    /// Logo em raios; `animated` = pontas pulsando em onda (indicador de "trabalhando").
    pub fn burst(size: f32, color: &str, animated: bool) -> Node {
        node(NodeKind::Burst { size, color: Some(color.into()), rays: 12, animated, blink: false })
    }
    /// Logo em raios piscando (o logo inteiro some e volta, devagar).
    pub fn burst_blink(size: f32, color: &str) -> Node {
        node(NodeKind::Burst { size, color: Some(color.into()), rays: 12, animated: false, blink: true })
    }
    pub fn dot(size: f32, color: &str, pulse: bool) -> Node {
        node(NodeKind::Dot { size, color: Some(color.into()), pulse })
    }
}

// =============================================================================================
// Runtime (Rust)
// =============================================================================================

/// Evento entregue ao laço principal do plugin.
pub enum Event<E> {
    Host(HostMsg),
    /// Eventos do próprio plugin (threads de fundo, timers).
    Custom(E),
}

/// Canal de saída para a ilha. Clonável e usável de qualquer thread.
#[derive(Clone)]
pub struct Ctx {
    out: Arc<Mutex<std::io::Stdout>>,
}

impl Ctx {
    pub fn send(&self, msg: &PluginMsg) {
        if let Ok(line) = serde_json::to_string(msg) {
            if let Ok(mut out) = self.out.lock() {
                let _ = writeln!(out, "{line}");
                let _ = out.flush();
            }
        }
    }
    pub fn view(&self, view: View) {
        self.send(&PluginMsg::View(view));
    }
    pub fn commands(&self, items: Vec<Command>) {
        self.send(&PluginMsg::Commands { items });
    }
    pub fn alert(&self, alert: Alert) {
        self.send(&PluginMsg::Alert(alert));
    }
    pub fn dismiss(&self, id: &str) {
        self.send(&PluginMsg::Dismiss { id: id.into() });
    }
    pub fn status(&self, text: impl Into<String>) {
        self.send(&PluginMsg::Status { text: text.into() });
    }
    pub fn options(&self, key: &str, options: Vec<SettingOption>) {
        self.send(&PluginMsg::Options { key: key.into(), options });
    }
    pub fn set_settings(&self, settings: Value) {
        self.send(&PluginMsg::SetSettings { settings });
    }
    pub fn log(&self, message: impl Into<String>) {
        self.send(&PluginMsg::Log { message: message.into() });
    }
}

/// Roda o plugin: lê as mensagens da ilha numa thread e entrega tudo (mais os eventos que o
/// próprio plugin mandar pelo `Sender`) a `main`. Quando a ilha fecha o stdin, chega
/// `HostMsg::Shutdown` e o processo termina ao fim de `main`.
pub fn run<E: Send + 'static>(main: impl FnOnce(Ctx, Receiver<Event<E>>, Sender<Event<E>>)) {
    let (tx, rx) = mpsc::channel::<Event<E>>();
    let reader_tx = tx.clone();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<HostMsg>(&line) {
                Ok(msg) => {
                    // Cliques e comandos vêm de uma ação do usuário na ilha: repassa o direito
                    // de trazer janelas para a frente (apps abertos pelo plugin aparecem na
                    // frente, não atrás).
                    if matches!(msg, HostMsg::Action { .. } | HostMsg::Primary) {
                        allow_foreground();
                    }
                    if reader_tx.send(Event::Host(msg)).is_err() {
                        return;
                    }
                }
                Err(e) => eprintln!("mensagem inválida da ilha: {e}: {line}"),
            }
        }
        let _ = reader_tx.send(Event::Host(HostMsg::Shutdown));
    });
    let ctx = Ctx { out: Arc::new(Mutex::new(std::io::stdout())) };
    main(ctx, rx, tx);
}

#[cfg(windows)]
#[link(name = "user32")]
extern "system" {
    fn AllowSetForegroundWindow(process_id: u32) -> i32;
}

/// Deixa qualquer processo trazer a própria janela para a frente (só funciona logo após uma
/// ação do usuário, quando este processo recebeu esse direito da ilha).
pub fn allow_foreground() {
    #[cfg(windows)]
    unsafe {
        const ASFW_ANY: u32 = u32::MAX;
        AllowSetForegroundWindow(ASFW_ANY);
    }
}

// =============================================================================================
// Utilidades
// =============================================================================================

/// Base64 padrão (para mandar imagens em `Node::Image`).
pub fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// Decodifica base64 (ignora espaços e um prefixo `data:...;base64,`).
pub fn unbase64(text: &str) -> Option<Vec<u8>> {
    let text = text.split_once("base64,").map_or(text, |(_, rest)| rest);
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Lê uma configuração com valor padrão.
pub fn setting<T: serde::de::DeserializeOwned>(settings: &Value, key: &str, default: T) -> T {
    settings
        .get(key)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or(default)
}

/// Primeira linha não vazia, cortada em `max` caracteres (com "…").
pub fn ellipsize(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    if line.chars().count() <= max {
        line.to_string()
    } else {
        let mut s: String = line.chars().take(max.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_ida_e_volta() {
        for data in [&b""[..], b"a", b"ab", b"abc", b"abcd", &[0, 255, 128, 7, 9]] {
            assert_eq!(unbase64(&base64(data)).unwrap(), data);
        }
        assert_eq!(base64(b"Man"), "TWFu");
    }

    #[test]
    fn view_serializa() {
        use ui::*;
        let view = View {
            compact: Some(Compact { left: vec![icon("E768", 16.0, None)], right: vec![] }),
            expanded: Some(row(vec![text("Olá", TextStyle::Title).grow(1.0), button("E768", 32.0, "play")])),
            ..Default::default()
        };
        let json = serde_json::to_string(&PluginMsg::View(view.clone())).unwrap();
        match serde_json::from_str::<PluginMsg>(&json).unwrap() {
            PluginMsg::View(back) => assert_eq!(back, view),
            _ => panic!(),
        }
    }

    #[test]
    fn manifesto_com_lista() {
        let m: Manifest = serde_json::from_str(
            r#"{"id":"x","name":"X","main":"x.exe","settings":[
                {"key":"items","title":"Itens","type":"list","item_title":"name",
                 "fields":[{"key":"name","title":"Nome","type":"text"},
                           {"key":"path","title":"Arquivo","type":"path"}]},
                {"key":"n","title":"N","type":"slider","min":0,"max":10,"default":3}]}"#,
        )
        .unwrap();
        let d = m.default_settings();
        assert_eq!(d["items"], json!([]));
        assert_eq!(d["n"], json!(3.0));
    }
}
