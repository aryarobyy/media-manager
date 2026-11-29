# Media Manager

Aplikasi manajemen foto & video native Linux (Rust + GTK4 + libadwaita).

- Grid thumbnail foto & video dari folder (rekursif), zoom ukuran tile
- Hover di thumbnail video → preview autoplay tanpa suara
- Filter Semua / Foto / Video
- Album dan tag (SQLite)
- Rename, pindah, buang ke Trash (dengan konfirmasi)
- Player video bawaan berbasis libmpv: play/pause, seek, volume, fullscreen, shortcut keyboard, lanjut dari posisi terakhir

Rencana lanjutan ada di [FEATURES.md](FEATURES.md), [UI.md](UI.md), dan [PLAYER.md](PLAYER.md).

## Kebutuhan

GTK ≥ 4.12, libadwaita ≥ 1.5, libmpv (mpv ≥ 0.37), ffmpeg, Rust stable.

### Ubuntu 24.04 / Debian 13

```bash
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev \
  libgtk-4-media-gstreamer gstreamer1.0-plugins-good gstreamer1.0-plugins-bad \
  gstreamer1.0-libav libmpv-dev ffmpeg
```

### Fedora 40+

```bash
sudo dnf install gcc pkgconf gtk4-devel libadwaita-devel mpv-libs-devel ffmpeg \
  gstreamer1-plugins-good gstreamer1-plugins-bad-free gstreamer1-libav
```

(`ffmpeg` dan `gstreamer1-libav` dari RPM Fusion.)

### Arch

```bash
sudo pacman -S base-devel gtk4 libadwaita mpv ffmpeg gst-plugins-good gst-plugins-bad gst-libav
```

### Rust

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

## Build & jalankan

```bash
cargo build --release
./target/release/media-manager ~/Pictures
```

Argumen folder opsional; default ke folder Pictures. Test: `cargo test`.

Data tersimpan di:
- Database album/tag/posisi resume: `~/.local/share/media-manager/db.sqlite`
- Cache thumbnail: `~/.cache/media-manager/thumbs/`

## Shortcut player

| Tombol | Aksi |
|---|---|
| Space | Play / pause |
| ← / → | Mundur / maju 5 detik |
| ↑ / ↓ | Volume |
| F | Fullscreen |
| M | Mute |
| Esc | Keluar fullscreen |

## Troubleshooting

Video di player hitam tapi waktu berjalan → coba backend GL lain dan laporkan hasilnya:

```bash
GDK_DEBUG=gl-glx ./target/release/media-manager      # paksa GLX (X11)
MM_MPV_LOG=1 ./target/release/media-manager          # log mpv ke terminal
MM_MPV_OPTS="vd-lavc-dr=no" ./target/release/media-manager   # opsi mpv tambahan
```

Status: di VM tanpa GPU (Xvfb + llvmpipe) render video belum konsisten; belum diuji di mesin dengan GPU.

## Development

`check.sh` sinkron ke VM build (`VM=user@host ./check.sh`), lalu `cargo build` + `cargo test` di sana dan menampilkan error saja.
