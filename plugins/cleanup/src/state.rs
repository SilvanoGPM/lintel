//! Estado compartilhado entre o laço do plugin (paleta, ilha, alertas) e a janela.

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::Mutex;

use island_sdk::{Ctx, Event};

use crate::clean::{Item, Report};

/// Eventos do próprio plugin (threads de fundo e a janela).
pub enum Custom {
    /// Analisar o que dá para limpar (`true` = mesmo que a última análise seja recente).
    Analyze(bool),
    Analyzed(Vec<Item>),
    /// Limpar estes itens (ids).
    Clean(Vec<String>),
    Cleaned { report: Report, dry: bool },
    /// Uma verificação do disco terminou (a lista de node_modules/builds mudou).
    Scanned,
    /// A janela abriu (`true`) ou fechou.
    #[allow(dead_code)]
    Window(bool),
}

pub type Tx = Sender<Event<Custom>>;

#[derive(Default)]
pub struct Shared {
    pub items: Vec<Item>,
    pub analyzing: bool,
    pub cleaning: bool,
    /// Unix da última análise (0 = nunca).
    pub analyzed_at: u64,
    pub dry_run: bool,
}

pub struct Env {
    pub data_dir: PathBuf,
    pub ctx: Ctx,
    pub tx: Mutex<Tx>,
    pub shared: Mutex<Shared>,
}

impl Env {
    pub fn send(&self, c: Custom) {
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(Event::Custom(c));
        }
    }
}
