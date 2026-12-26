# Panduan Media Manager

Pasang sekali, lalu buka dari menu aplikasi seperti app biasa. Tidak perlu `cargo` atau build apa pun.

**Sistem yang didukung:** Ubuntu 24.04 ke atas, Linux Mint 22, Pop!_OS 24.04, Debian 13 (64-bit / amd64).

---

## 1. Install lewat apt (disarankan)

Buka Terminal (`Ctrl+Alt+T`), lalu jalankan dua perintah ini berurutan. Perintah pertama cukup sekali saja:

```bash
sudo wget -O /etc/apt/sources.list.d/media-manager.sources https://github.com/aryarobyy/media-manager/releases/latest/download/media-manager.sources
```

```bash
sudo apt update && sudo apt install media-manager
```

Setelah itu versi baru ikut terpasang saat kamu memperbarui sistem.

## 2. Install dari file `.deb`

Pakai cara ini kalau tidak mau menambah repo apt. Ambil paket terbaru dari halaman [Releases](https://github.com/aryarobyy/media-manager/releases) dan simpan di folder `Downloads`.

### Cara A: lewat terminal

Buka Terminal, lalu:

```bash
cd ~/Downloads
sudo apt install ./media-manager_*.deb
```

Gunakan pola `*.deb` jika hanya ada satu paket Media Manager di folder tersebut. Masukkan password laptop kalau diminta. `apt` otomatis memasang dependensinya (GTK, libadwaita, libmpv, ffmpeg, GStreamer).

> Tanda `./` di depan nama file wajib. Tanpa itu `apt` mencari paket di internet, bukan file di folder ini.
> Jangan pakai `sudo dpkg -i`, karena `dpkg` tidak memasang dependency.

### Cara B: dobel-klik

Dobel-klik file `.deb` di file manager, lalu klik **Install**.
- **Linux Mint:** terbuka di *Package Installer*, langsung bisa.
- **Ubuntu:** terbuka di *App Center*. Kalau tombol Install tidak muncul atau gagal, pakai Cara A.

## 3. Buka aplikasinya

1. Tekan tombol **Super** (logo Windows) atau buka menu aplikasi.
2. Ketik **Media Manager**.
3. Klik icon film strip-nya.

Supaya selalu ada di dock: klik kanan icon saat app terbuka, pilih **Pin to Dash** (Ubuntu) atau **Add to panel / Pin to panel** (Mint).

## 4. Pertama kali dibuka

App akan bertanya apakah Media Manager boleh menjadi app utama untuk foto dan video. Pilih **Jadikan Utama** supaya foto dan video yang kamu klik di file manager langsung terbuka di sini, atau **Tidak** untuk membiarkan pengaturan sekarang. Pertanyaan ini muncul sekali saja. Kalau berubah pikiran, buka menu **☰** lalu pilih **Jadikan app utama**. Untuk kembali ke app lain, ubah di bagian aplikasi default pada pengaturan sistem.

Setelah itu app menampilkan folder **Pictures** dan **Videos** kamu.

Untuk menambah folder lain (misalnya hardisk eksternal):
1. Klik menu **☰** di kanan atas, pilih **Pengaturan folder**.
2. Tambah folder, lalu atur apakah subfolder ikut dibaca.

Folder yang ditambahkan muncul di sidebar bagian **Folder**.

## 5. Cara pakai

### Library

| Aksi | Caranya |
|---|---|
| Preview video | Arahkan kursor ke tile video, video langsung main tanpa suara |
| Buka video / foto | Dobel-klik tile |
| Buka dengan app lain | Klik kanan tile, pilih **Buka dengan app lain…** |
| Rename, pindah, hapus, album, tag | Klik kanan tile |
| Cari file | `Ctrl+F`, lalu ketik nama file, nama folder, atau tag |
| Filter foto / video | Dropdown **All / Photos / Videos** |
| Ukuran tile | Slider di kanan atas |
| Batal hapus | Klik **Undo** di notifikasi yang muncul setelah Move to Trash |

### Favorit, rating, dan Recently played

Arahkan kursor ke tile, lalu:

| Tombol | Fungsi |
|---|---|
| `H` | Tandai / hapus favorit (ikon hati) |
| `1` – `5` | Beri rating bintang (tekan angka yang sama lagi untuk menghapus) |
| `0` | Hapus rating |

Sidebar **Collections**:
- **Favorites**: semua yang ditandai hati.
- **Top rated**: rating 4 bintang ke atas.
- **Recently played**: video yang terakhir diputar. Arahkan kursor ke tile untuk melihat posisi terakhir, misalnya *Stopped at 12:34 / 1:30:00*. Dobel-klik untuk lanjut dari posisi itu.

Sidebar **Timeline** mengelompokkan file per bulan. **Albums** dan **Tags** berisi kumpulan yang kamu buat sendiri.

### Penampil foto

| Tombol | Fungsi |
|---|---|
| `←` / `→` | Foto sebelumnya / berikutnya |
| `Z` atau dobel-klik | Ganti antara pas di jendela dan ukuran asli |
| `F` | Fullscreen |
| `Esc` | Keluar fullscreen, atau tutup |

### Player video

Untuk streaming, pilih **Buka URL Video** dari menu **☰** atau tekan `Ctrl+Shift+O`. Tempel tautan langsung HTTP atau HTTPS, misalnya ke file MP4 atau playlist HLS `.m3u8`, lalu pilih **Buka**. Tombol seek tersedia jika stream mendukungnya. Riwayat dan posisi tersimpan berlaku untuk file lokal.

Tombol dan mouse mengikuti bawaan [Haruna](https://haruna.kde.org), kecuali `Backspace`: di sini untuk play / pause, di Haruna untuk kembali ke 1×.

Saat video diputar, bar kontrol dan kursor hilang setelah 2 detik tanpa gerakan. Geser mouse untuk memunculkannya lagi. Saat video di-pause, keduanya tetap tampil.

| Tombol atau gestur | Fungsi |
|---|---|
| `Ctrl+O` | Buka file video |
| `Ctrl+Shift+O` | Buka tautan langsung video atau stream |
| `Space`, `Backspace`, atau klik kiri pada video | Play / pause |
| Dobel-klik pada video | Fullscreen |
| Klik kanan pada video atau tombol `Menu` | Buka menu |
| `[` / `]` | Perlambat / percepat 0,1× |
| `←` / `→` atau tombol back / forward mouse | Mundur / maju 5 detik |
| `Shift+←` / `Shift+→` | Mundur / maju 15 detik |
| `↓` / `↑` | Mundur / maju 30 detik |
| `9` / `0` atau roda mouse di atas video | Naikkan / turunkan volume |
| `M` atau klik tengah pada video | Mute |
| `S` | Screenshot, tersimpan di folder Pictures |
| `F` | Fullscreen |
| `Esc` | Keluar fullscreen |
| `P` | Tampilkan / sembunyikan playlist |
| `Shift+.` atau `N` | Video berikutnya |
| `Shift+,` | Video sebelumnya |
| `Page Up` / `Page Down` | Chapter berikutnya / sebelumnya. Di chapter terakhir, `Page Up` membuka video berikutnya |
| `.` / `,` | Maju / mundur satu frame |
| `F5` | Kembali ke awal video |
| Tombol media **Stop** | Hentikan playback. Tekan `Space` untuk melanjutkan pemutaran |
| `Ctrl+Shift+P` | Lompat ke posisi yang tersimpan |
| `L` | Tandai awal, tandai akhir, lalu hapus pengulangan A–B |
| `H` | Favorit. Untuk rating, klik bintang di bilah kontrol |
| `Ctrl+H` | Tampilkan / sembunyikan bilah judul |
| `Ctrl+Q` | Keluar dari aplikasi |

Angka kecepatan di bilah kontrol juga membuka menu untuk memperlambat, mempercepat, atau kembali ke 1×.

| Tombol | Fungsi |
|---|---|
| `Shift+2` / `Shift+3` | Track audio sebelumnya / berikutnya |
| `Alt+S` | Tambah file subtitle |
| `Ctrl+S` | Tampilkan / sembunyikan subtitle |
| `Shift+J` / `J` | Track subtitle sebelumnya / berikutnya |
| `Ctrl+←` / `Ctrl+→` | Cue subtitle sebelumnya / berikutnya, atau 5 detik jika tidak ada subtitle |
| `Z` / `Shift+Z` | Majukan / tunda waktu tampil subtitle |
| `R` / `Shift+R` | Naikkan / turunkan posisi subtitle |
| `Ctrl+Z` / `Ctrl+X` | Perbesar / perkecil subtitle |
| `Ctrl+R` / `Ctrl+E` | Putar gambar searah / berlawanan arah jarum jam |
| `Ctrl++` / `Ctrl+-` / `Ctrl+0` | Perbesar / perkecil / reset zoom |
| `Ctrl+Alt+panah` | Geser gambar |
| `1` / `2` / `Ctrl+1` | Naikkan / turunkan / reset kontras |
| `3` / `4` / `Ctrl+3` | Naikkan / turunkan / reset kecerahan |
| `5` / `6` / `Ctrl+5` | Naikkan / turunkan / reset gamma |
| `7` / `8` / `Ctrl+7` | Naikkan / turunkan / reset saturasi |
| `D` | Aktifkan / nonaktifkan deinterlace |

Arahkan kursor ke timeline untuk melihat cuplikan. Saat kursor diam, pemutar memperbarui cuplikan ke posisi yang lebih dekat dengan kursor. Posisi terakhir setiap video disimpan otomatis, jadi video yang dibuka lagi akan lanjut dari situ.

## 6. Update ke versi baru

Kalau dipasang lewat apt:

```bash
sudo apt update && sudo apt install media-manager
```

Kalau dipasang dari file, download `.deb` versi baru, lalu jalankan:

```bash
sudo apt install ./media-manager_<versi>_amd64.deb
```

Album, tag, rating, favorit, dan posisi video tetap tersimpan.

## 7. Uninstall

```bash
sudo apt remove media-manager
```

Kalau dipasang lewat apt, hapus juga repo-nya:

```bash
sudo rm /etc/apt/sources.list.d/media-manager.sources
```

Data pribadi (album, tag, rating, posisi video, cache thumbnail) tidak ikut terhapus. Kalau mau dihapus juga:

```bash
rm -rf ~/.local/share/media-manager ~/.cache/media-manager
```

## 8. Kalau ada masalah

**Icon belum muncul di menu setelah install.** Logout lalu login lagi. Kalau masih belum:

```bash
sudo update-desktop-database
```

**Video di player hitam, tapi waktunya berjalan.** Coba buka app dengan backend grafis lain:

```bash
GDK_DEBUG=gl-glx media-manager
```

Kalau masih hitam, jalankan perintah ini dan kirim hasilnya sebagai issue di GitHub:

```bash
MM_MPV_LOG=1 media-manager 2>&1 | tail -40
```

**Thumbnail video tidak muncul.** Pastikan `ffmpeg` terpasang:

```bash
sudo apt install ffmpeg
```

**Install gagal karena dependency.** Perbarui daftar paket dulu, lalu ulangi install:

```bash
sudo apt update
```
