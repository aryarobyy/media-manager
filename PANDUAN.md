# Panduan Media Manager

Pasang sekali, lalu buka dari menu aplikasi seperti app biasa. Tidak perlu `cargo` atau build apa pun.

**Sistem yang didukung:** Ubuntu 24.04 ke atas, Linux Mint 22, Pop!_OS 24.04, Debian 13 (64-bit / amd64).

---

## 1. Download

Ambil file `media-manager_0.3.0_amd64.deb` dari halaman **Releases** repo ini, simpan di folder `Downloads`.

## 2. Install

### Cara A: lewat terminal (paling pasti)

Buka Terminal (`Ctrl+Alt+T`), lalu:

```bash
cd ~/Downloads
sudo apt install ./media-manager_0.3.0_amd64.deb
```

Masukkan password laptop kalau diminta. `apt` otomatis memasang semua yang dibutuhkan (GTK, libadwaita, libmpv, ffmpeg, GStreamer).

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

App langsung menampilkan folder **Pictures** dan **Videos** kamu.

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

### Player video

| Tombol | Fungsi |
|---|---|
| `Space` | Play / pause |
| `←` / `→` | Mundur / maju 5 detik |
| `↑` / `↓` | Volume |
| `M` | Mute |
| `F` | Fullscreen |
| `Esc` | Keluar fullscreen |
| `L` | Tampilkan / sembunyikan playlist |
| `N` / `P` (atau `PageDown` / `PageUp`) | Video berikutnya / sebelumnya |
| `H`, `1` – `5`, `0` | Favorit dan rating, sama seperti di library |

Arahkan kursor ke seek bar untuk melihat cuplikan frame di waktu itu. Posisi terakhir setiap video disimpan otomatis, jadi video yang dibuka lagi akan lanjut dari situ.

## 6. Update ke versi baru

Download `.deb` versi baru, lalu jalankan perintah yang sama seperti saat install:

```bash
sudo apt install ./media-manager_<versi>_amd64.deb
```

Album, tag, rating, favorit, dan posisi video tetap tersimpan.

## 7. Uninstall

```bash
sudo apt remove media-manager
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
