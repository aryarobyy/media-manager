# Media Manager

## Install (Ubuntu/Debian)

Panduan lengkap langkah demi langkah (install, cara pakai, shortcut, update, troubleshooting): **[PANDUAN.md](PANDUAN.md)**.

Untuk Ubuntu 24.04+, Debian 13, Linux Mint 22, dan Pop!_OS 24.04 (amd64). Daftarkan repo apt-nya sekali, lalu pasang:

```bash
sudo wget -O /etc/apt/sources.list.d/media-manager.sources https://github.com/aryarobyy/media-manager/releases/latest/download/media-manager.sources
```

```bash
sudo apt update && sudo apt install media-manager
```

Versi baru ikut terpasang lewat `sudo apt upgrade`. Bisa juga tanpa repo: unduh `.deb` dari [Releases](https://github.com/aryarobyy/media-manager/releases) lalu klik dua kali.

Buka **Media Manager** dari menu aplikasi. Untuk mencopotnya:

```bash
sudo apt remove media-manager
```

### Build .deb sendiri

Di Ubuntu, pasang dependensi build di bagian [Development](#development), lalu jalankan dari root repo:

```bash
./packaging/build-deb.sh
```

Paket `.deb` akan dibuat di `target/deb/`.

### Merilis versi baru

Naikkan `version` di `Cargo.toml`, commit, lalu push tag `v<versi>`. GitHub Actions membuat `.deb` dan indeks apt bertanda tangan, lalu menerbitkannya di Releases.

Penandatanganan memakai secret repo `APT_SIGNING_KEY`. Buat kuncinya sekali saja di Linux:

```bash
gpg --batch --passphrase '' --quick-gen-key "Media Manager apt" ed25519 sign never
```

```bash
gpg --armor --export-secret-keys "Media Manager apt"
```

Simpan seluruh keluaran perintah kedua sebagai secret `APT_SIGNING_KEY` di **Settings → Secrets and variables → Actions**. Jangan commit atau bagikan isinya, dan simpan cadangannya: jika kunci diganti, semua pengguna harus mengunduh ulang file `media-manager.sources`.

Tanpa secret itu, rilis hanya berisi file `.deb` dan instalasi lewat apt belum bisa dipakai. Setelah secret dipasang, buka **Actions**, pilih workflow rilis versi terakhir, lalu **Re-run all jobs**.

## Fitur

Aplikasi manajemen foto & video native Linux (Rust + GTK4 + libadwaita).

- Grid thumbnail foto & video dari folder (rekursif), zoom ukuran tile
- Hover di thumbnail video → preview autoplay tanpa suara
- Filter Semua / Foto / Video
- Penampil foto bawaan, dan bisa dijadikan app utama untuk foto dan video
- Album dan tag (SQLite)
- Favorit dan rating 1–5 bintang dari thumbnail, menu item, atau player. Gunakan H untuk favorit dan 0 untuk menghapus rating. Sidebar menampilkan Favorit dan item dengan rating minimal 4 bintang.
- Riwayat 200 video terakhir dengan indikator progres, posisi berhenti, dan status sudah ditonton. Buka video dari riwayat untuk melanjutkan pemutaran.
- Rename, pindah, buang ke Trash (dengan konfirmasi)
- Player video bawaan berbasis libmpv dengan preview timeline, kecepatan per 0,1×, screenshot, shortcut keyboard, dan lanjut dari posisi terakhir
- Buka tautan video HTTP dan HTTPS langsung dari menu atau dengan `Ctrl+Shift+O`, termasuk MP4 dan HLS

Rencana lanjutan ada di [FEATURES.md](FEATURES.md), [UI.md](UI.md), dan [PLAYER.md](PLAYER.md).

## Development

### Kebutuhan

GTK ≥ 4.12, libadwaita ≥ 1.5, libmpv (mpv ≥ 0.37), ffmpeg, Rust stable.

#### Ubuntu 24.04 / Debian 13

```bash
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev \
  libgtk-4-media-gstreamer gstreamer1.0-plugins-good gstreamer1.0-plugins-bad \
  gstreamer1.0-libav libmpv-dev ffmpeg
```

#### Fedora 40+

```bash
sudo dnf install gcc pkgconf gtk4-devel libadwaita-devel mpv-libs-devel ffmpeg \
  gstreamer1-plugins-good gstreamer1-plugins-bad-free gstreamer1-libav
```

(`ffmpeg` dan `gstreamer1-libav` dari RPM Fusion.)

#### Arch

```bash
sudo pacman -S base-devel gtk4 libadwaita mpv ffmpeg gst-plugins-good gst-plugins-bad gst-libav
```

#### Rust

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

### Build & jalankan

```bash
cargo build --release
./target/release/media-manager ~/Pictures
```

Argumen folder opsional; default ke folder Pictures. Test: `cargo test`.

`check.sh` sinkron ke VM build (`VM=user@host ./check.sh`), lalu `cargo build` + `cargo test` di sana dan menampilkan error saja.

Data tersimpan di:
- Database album/tag/posisi resume: `~/.local/share/media-manager/db.sqlite`
- Cache thumbnail: `~/.cache/media-manager/thumbs/`

## Shortcut player

Kontrol player mengikuti bawaan Haruna. Klik kiri pada video untuk play / pause, dobel-klik untuk fullscreen, dan klik kanan untuk membuka menu. Gunakan `[` / `]` untuk mengatur kecepatan 0,1× per tekan. Berbeda dari Haruna, `Backspace` di sini untuk play / pause. Lihat [panduan player](PANDUAN.md#player-video) untuk daftar pintasan lainnya.

## Troubleshooting

Video di player hitam tapi waktu berjalan → coba backend GL lain dan laporkan hasilnya:

```bash
GDK_DEBUG=gl-glx ./target/release/media-manager      # paksa GLX (X11)
MM_MPV_LOG=1 ./target/release/media-manager          # log mpv ke terminal
MM_MPV_OPTS="vd-lavc-dr=no" ./target/release/media-manager   # opsi mpv tambahan
```

Status: di VM tanpa GPU (Xvfb + llvmpipe) render video belum konsisten; belum diuji di mesin dengan GPU.

## Lisensi

MIT, lihat [LICENSE](LICENSE).
