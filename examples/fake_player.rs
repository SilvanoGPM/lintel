//! Player de teste: toca um áudio (pode ser silencioso) via `Windows.Media.Playback.MediaPlayer`,
//! publicando título/artista/capa nos controles de mídia do Windows. Serve para testar a ilha
//! sem depender do Spotify/navegador.
//!
//! Uso: cargo run --example fake_player -- <audio.wav> <capa.png> [titulo] [artista] [segundos]

use std::time::Duration;

use windows::core::{Result, HSTRING};
use windows::Media::Core::MediaSource;
use windows::Media::MediaPlaybackType;
use windows::Media::Playback::{MediaPlaybackItem, MediaPlayer};
use windows::Storage::StorageFile;
use windows::Storage::Streams::RandomAccessStreamReference;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("uso: fake_player <audio> <capa.png> [titulo] [artista] [segundos]");
        std::process::exit(2);
    }
    let title = args.get(3).map(String::as_str).unwrap_or("Midnight Drive");
    let artist = args.get(4).map(String::as_str).unwrap_or("Teste da Ilha");
    let seconds: u64 = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(120);

    unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };

    let audio = StorageFile::GetFileFromPathAsync(&HSTRING::from(&args[1]))?.get()?;
    let cover = StorageFile::GetFileFromPathAsync(&HSTRING::from(&args[2]))?.get()?;

    let item = MediaPlaybackItem::Create(&MediaSource::CreateFromStorageFile(&audio)?)?;
    let props = item.GetDisplayProperties()?;
    props.SetType(MediaPlaybackType::Music)?;
    props.MusicProperties()?.SetTitle(&HSTRING::from(title))?;
    props.MusicProperties()?.SetArtist(&HSTRING::from(artist))?;
    props.SetThumbnail(&RandomAccessStreamReference::CreateFromFile(&cover)?)?;
    item.ApplyDisplayProperties(&props)?;

    let player = MediaPlayer::new()?;
    player.SetSource(&item)?;
    player.SetIsLoopingEnabled(true)?;
    player.Play()?;

    println!("tocando \"{title}\" — {artist} por {seconds}s");
    std::thread::sleep(Duration::from_secs(seconds));
    Ok(())
}
