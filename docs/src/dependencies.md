# Dépendances externes

`tbx` ne réimplémente pas tous les traitements : plusieurs commandes délèguent
un travail à un binaire externe présent dans le `PATH` ou à un service local.
Sans ces outils, les commandes concernées utilisent le repli indiqué ci-dessous
quand il existe, ou échouent avec un message explicite ; les autres outils
continuent de fonctionner.

Cette page détaille leur installation sur macOS, Linux/UNIX et Windows. Le
résumé de ce que chaque commande utilise se trouve aussi dans
[Installation](installation.md). Après installation, `tbx doctor` affiche les
binaires détectés et l'état du service IA.

## Vue d'ensemble

| Outil `tbx` | Dépendance externe | Si absente | Surcharge |
|---|---|---|---|
| `img optimize` | `cwebp` | WebP sans perte | `TBX_CWEBP` |
| `audio transcribe`, `meeting` | `whisper-cli` (whisper.cpp) ou `whisper`, et un modèle | Erreur explicite | `--whisper-bin` / `TBX_WHISPER_BIN`, `--model` / `TBX_WHISPER_MODEL` |
| `pdf to-img`, `pdf ocr` | `pdftoppm` ou `mutool` ; `ocrmypdf` ou `tesseract` | Erreur explicite | `TBX_PDFTOPPM`, `TBX_MUTOOL` |
| `doc to-md` | `pandoc`, `markitdown`, `docling` | Moteur natif pour les formats natifs ; erreur pour les autres | `--engine` |
| `media fetch` | `yt-dlp` (et `ffmpeg` pour yt-dlp) | Erreur explicite | `--yt-dlp-bin` / `TBX_YTDLP_BIN` |
| `web screenshot` | Chromium, Chrome ou Edge ; Playwright pour `--full-page` et `--selector` | Erreur explicite | `--browser` / `TBX_CHROME_BIN` |
| `archive` | `age` (chiffrement), `zstd` (`.tar.zst`) | Erreur explicite | — |
| `search` | `zstd` (`.tar.zst`), `git` (dépôt Git) | Erreur explicite | — |
| Outils IA, `meeting` | Ollama ou endpoint compatible OpenAI | Erreur pour les outils IA | Voir [Installation](installation.md) |

Les binaires doivent être accessibles dans le `PATH`, sauf si leur chemin est
surchargé par une option ou une variable. Les formats déjà pris en charge
nativement par `doc to-md` (PDF, DOCX, XLSX, PPTX, HTML, EPUB, Markdown,
texte, etc.) n'ont besoin d'aucun binaire ; les formats externes (DOC, ODT,
RTF, ODS, ODP, PPSX, MSG) nécessitent Pandoc, MarkItDown ou Docling.

`markitdown` demande actuellement Python < 3.15 ; si le Python par défaut de
la plateforme est plus récent, utilisez Python 3.12 pour les outils Python
avec l'option `--python` de `pipx`.
`pipx ensurepath` peut afficher que le dossier est déjà dans le `PATH` : c'est
normal, aucune action n'est nécessaire.

## macOS

Installez d'abord [Homebrew](https://brew.sh) si ce n'est pas déjà fait, puis :

```bash
# Outils système et binaires externes
brew install git webp whisper.cpp poppler mupdf-tools ocrmypdf \
  tesseract tesseract-lang pandoc yt-dlp age zstd ffmpeg pipx node \
  python@3.12

# Navigateur headless (facultatif si Chrome ou Edge est déjà installé)
brew install --cask google-chrome    # ou : brew install --cask microsoft-edge

# Outils Python ; rouvrez le terminal après `pipx ensurepath`
PYTHON312="$(brew --prefix python@3.12)/bin/python3.12"
pipx ensurepath
pipx install --python "$PYTHON312" markitdown
pipx install --python "$PYTHON312" docling

# Playwright pour les captures pleine page ou d'un élément
npm install -g playwright
playwright install chromium

# Modèle Whisper (tbx ne télécharge jamais les modèles)
mkdir -p ~/models
curl -L -o ~/models/ggml-small.bin \
  https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.bin
export TBX_WHISPER_MODEL="$HOME/models/ggml-small.bin"
```

`brew install whisper.cpp` installe `whisper-cli`. Homebrew nomme le paquet
`whisper.cpp` ; l'ancien nom `whisper-cpp` reste disponible comme alias.
`ocrmypdf` installé par Homebrew tire déjà Tesseract, Ghostscript et ffmpeg.
Le cask Homebrew `chromium` est désactivé par Gatekeeper : installez Chrome ou
Edge. Le Chromium téléchargé par `playwright install chromium` ci-dessus est
réservé au backend Playwright (`--full-page` / `--selector`) et n'est pas
recherché par `tbx` pour les captures simples.
Le modèle `ggml-small.bin` pèse environ 466 Mo ; remplacez `small` par `base`,
`medium`, `large` ou un autre modèle si nécessaire. Pour conserver le chemin du
modèle, ajoutez la ligne `export TBX_WHISPER_MODEL=...` à `~/.zshrc` ou
`~/.bashrc`, ou passez `--model`.

## Linux et UNIX

Sous Windows, vous pouvez utiliser WSL2 et suivre les instructions Linux. Sur
les autres UNIX (FreeBSD, etc.), utilisez les paquets de la plateforme ; `tbx`
cherche les mêmes noms de binaires dans le `PATH`.

Sur Linux, si `npm install -g` refuse d'écrire dans le dossier global, utilisez
`sudo npm install -g playwright` ou configurez un prefix npm personnel.
Après `pipx ensurepath`, rouvrez le terminal pour que les commandes installées
par `pipx` apparaissent dans le `PATH`.

### Debian / Ubuntu

```bash
sudo apt update
sudo apt install -y build-essential cmake git webp poppler-utils \
  mupdf-tools ocrmypdf tesseract-ocr tesseract-ocr-fra \
  tesseract-ocr-eng pandoc yt-dlp age zstd ffmpeg pipx nodejs npm

# Navigateur headless, au choix
sudo apt install -y chromium-browser   # Ubuntu
# sudo apt install -y chromium         # Debian

# Outils Python ; rouvrez le terminal après `pipx ensurepath`
pipx ensurepath
pipx install markitdown
pipx install docling

# Playwright pour les captures pleine page ou d'un élément
npm install -g playwright
playwright install chromium
```

### Fedora

```bash
sudo dnf install -y gcc gcc-c++ make cmake git libwebp-tools \
  poppler-utils mupdf ocrmypdf tesseract tesseract-langpack-fra \
  tesseract-langpack-eng pandoc yt-dlp age zstd ffmpeg-free pipx \
  nodejs npm chromium

pipx ensurepath
pipx install markitdown
pipx install docling

npm install -g playwright
playwright install chromium
```

Le paquet source MuPDF s'appelle `mupdf` ; son outil en ligne de commande est
`mutool`.

### Arch Linux

```bash
sudo pacman -S --needed base-devel cmake git libwebp whisper-cpp poppler \
  mupdf-tools tesseract tesseract-data-fra tesseract-data-eng pandoc-cli \
  yt-dlp age zstd ffmpeg ghostscript python-pipx nodejs npm chromium

pipx ensurepath

# OCRmyPDF n'est pas dans les dépôts officiels Arch
pipx install ocrmypdf
pipx install markitdown
pipx install docling

npm install -g playwright
playwright install chromium
```

Sur Arch, le paquet `whisper-cpp` fournit `whisper-cli` et Pandoc est
distribué sous le nom `pandoc-cli`.

### Whisper.cpp sur Ubuntu et Fedora

Ubuntu 24.04 ne fournit pas de paquet Whisper.cpp. Sous Fedora, le paquet
`whisper-cpp` ne contient que les bibliothèques et n'installe pas
`whisper-cli`. Compilez-le depuis les sources :

```bash
git clone https://github.com/ggml-org/whisper.cpp
cd whisper.cpp
cmake -B build -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF
cmake --build build -j --config Release
sudo install -m 0755 build/bin/whisper-cli /usr/local/bin/whisper-cli
```

Sur Arch, sautez cette compilation et utilisez le paquet `whisper-cpp`
installé ci-dessus, qui fournit `whisper-cli`.

```bash
# Modèle Whisper, commun à toutes les distributions Linux
mkdir -p ~/models
curl -L -o ~/models/ggml-small.bin \
  https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.bin
export TBX_WHISPER_MODEL="$HOME/models/ggml-small.bin"
```

Ajoutez cet `export` à `~/.bashrc` ou `~/.zshrc` pour le conserver, ou passez
`--model` à la commande.

Sous Linux, Tesseract a besoin des paquets de données de langue
(`tesseract-ocr-fra`, `tesseract-ocr-eng`, `tesseract-langpack-*`,
`tesseract-data-*`, etc.). Vérifiez les langues installées avec
`tesseract --list-langs`.

## Windows

Dans PowerShell. `winget` est inclus dans Windows 11 et disponible via
l'App Installer sous Windows 10.

```powershell
# Outils système et binaires externes
winget install -e --id=Git.Git
winget install -e --id=Google.Libwebp
winget install -e --id=oschwartz10612.Poppler
winget install -e --id=ArtifexSoftware.mutool
winget install -e --id=UB-Mannheim.TesseractOCR
winget install -e --id=JohnMacFarlane.Pandoc
winget install -e --id=yt-dlp.yt-dlp
winget install -e --id=FiloSottile.age
winget install -e --id=Meta.Zstandard
winget install -e --id=Gyan.FFmpeg
winget install -e --id=Python.Python.3.12
winget install -e --id=OpenJS.NodeJS.LTS

# Navigateur (facultatif si Chrome ou Edge est déjà installé)
winget install -e --id=Google.Chrome
# ou : winget install -e --id=Microsoft.Edge
```

Rouvrez PowerShell pour recharger le `PATH`, puis :

```powershell
# Installez pipx, puis rouvrez PowerShell après ensurepath
py -3.12 -m pip install --user pipx
py -3.12 -m pipx ensurepath

# Dans le nouveau PowerShell
py -3.12 -m pipx install markitdown
py -3.12 -m pipx install docling

# Playwright pour les captures pleine page ou d'un élément
npm install -g playwright
playwright install chromium

# Modèle Whisper
New-Item -ItemType Directory -Force "$HOME\models" | Out-Null
curl.exe -L -o "$HOME\models\ggml-small.bin" `
  https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.bin
$env:TBX_WHISPER_MODEL = "$HOME\models\ggml-small.bin"
```

Pour conserver le chemin du modèle au-delà de la session PowerShell :

```powershell
setx TBX_WHISPER_MODEL "$HOME\models\ggml-small.bin"
```

Whisper.cpp n'est pas fourni par `winget`. Deux possibilités :

- télécharger une archive précompilée `whisper-bin-x64.zip` depuis les
  [préreleases de whisper.cpp](https://github.com/ggml-org/whisper.cpp/releases),
  l'extraire et ajouter le dossier au `PATH` ;
- compiler depuis les sources avec CMake et Visual Studio Build Tools
  (charge de travail « Développement Desktop en C++ », voir
  [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)) :

```powershell
winget install -e --id=Kitware.CMake
git clone https://github.com/ggml-org/whisper.cpp
cd whisper.cpp
cmake -B build -DBUILD_SHARED_LIBS=OFF
cmake --build build --config Release
# Binaire : build\bin\Release\whisper-cli.exe
```

Ajoutez ensuite `build\bin\Release` au `PATH`.

`tbx web screenshot` cherche Chrome, Chromium et Edge dans le `PATH`. Si votre
navigateur n'est pas trouvé (Edge n'apparaît pas non plus dans `tbx doctor`),
renseignez le chemin complet de l'exécutable :

```powershell
$env:TBX_CHROME_BIN = "C:\Program Files\Google\Chrome\Application\chrome.exe"
```

Adaptez le chemin à votre installation ; pour une installation par utilisateur,
Chrome se trouve généralement sous
`%LOCALAPPDATA%\Google\Chrome\Application\chrome.exe`.

Pour OCRmyPDF, installez d'abord Ghostscript depuis
<https://ghostscript.com/releases/gsdnld.html>, puis lancez
`pipx install ocrmypdf`. Sans Ghostscript, laissez simplement Tesseract : `tbx`
cherche d'abord `ocrmypdf` s'il est présent et bascule sur Tesseract sinon.

Pour ajouter le français à Tesseract, téléchargez `fra.traineddata` depuis
[tessdata_fast](https://github.com/tesseract-ocr/tessdata_fast) et placez-le
dans le dossier `tessdata` de l'installation Tesseract, puis vérifiez avec
`tesseract --list-langs`.

## Alternative : OpenAI Whisper

Pour utiliser OpenAI Whisper à la place de whisper.cpp :

```bash
pipx install openai-whisper
```

Le paquet `openai-whisper` fournit le binaire `whisper` et nécessite `ffmpeg`.
`meeting` détecte automatiquement `whisper-cli`, puis `whisper` ; `audio
transcribe` utilise `whisper-cli` par défaut. Passez `--whisper-bin whisper`
(ou définissez `TBX_WHISPER_BIN` sur `whisper`) pour forcer OpenAI Whisper,
notamment si whisper.cpp est aussi installé. Dans ce mode, la valeur de
`--model`/`TBX_WHISPER_MODEL` est un nom de modèle (par exemple `small`), et non
le chemin d'un fichier ggml. Sous macOS, si `pipx` utilise un Python trop
récent, ajoutez
`--python "$(brew --prefix python@3.12)/bin/python3.12"` à la commande
`pipx install`.

## Service IA

Les outils IA et le résumé de `meeting` utilisent par défaut **Ollama** sur
`http://localhost:11434`. Ollama est optionnel pour le reste de `tbx`.

```bash
# macOS
brew install ollama
brew services start ollama
```

```bash
# Linux
curl -fsSL https://ollama.com/install.sh | sh
```

```powershell
# Windows
winget install -e --id=Ollama.Ollama
```

Une fois Ollama démarré, récupérez les modèles utiles (ils ne sont jamais
téléchargés par `tbx`) :

```bash
ollama pull llava             # modèle de chat par défaut du provider Ollama
ollama pull llama3.2          # modèle de texte utilisé dans les exemples
ollama pull nomic-embed-text  # embeddings pour la recherche sémantique
```

Pour un autre modèle, utilisez `--model` ou `TBX_AI_MODEL`. Pour un endpoint
compatible OpenAI, définissez `TBX_AI_PROVIDER` sur `openai` ainsi que
`TBX_AI_BASE_URL`, `TBX_AI_API_KEY` et `TBX_AI_MODEL` ; les variables sont
détaillées dans [Installation](installation.md).

## Vérifier

```bash
tbx doctor
tbx ai check
```

`tbx doctor` liste les binaires de sa liste de détection (dont `ffprobe` et
`pdftotext`, non appelés directement par `tbx`) et l'état du provider IA.
Playwright et `mutool` n'y sont pas répertoriés : testez Playwright avec
`tbx web screenshot --full-page https://example.com`, et `mutool` avec une
commande `tbx pdf to-img`. Sous Linux, si Chromium ne se lance pas sur un
serveur sans environnement graphique, installez aussi ses bibliothèques
système (par exemple avec `playwright install --with-deps chromium` sur
Debian/Ubuntu).

## Prérequis pour compiler `tbx`

Cette page documente les outils appelés à l'exécution. Pour compiler `tbx`
depuis les sources, il faut en plus Git, Rust stable via
[rustup](https://rustup.rs) et un compilateur C, car SQLite est embarqué dans
le binaire :

- macOS : `xcode-select --install` ;
- Debian/Ubuntu : `sudo apt install build-essential` ;
- Fedora : `sudo dnf install gcc gcc-c++ make` ;
- Arch : `sudo pacman -S base-devel` ;
- Windows : Visual Studio Build Tools avec la charge de travail
  « Développement Desktop en C++ », puis rustup
  (`winget install -e --id=Rustlang.Rustup`).

L'installation de `tbx` lui-même est décrite dans
[Installation](installation.md).
