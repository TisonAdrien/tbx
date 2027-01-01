# Installation

## Depuis les sources

```bash
git clone https://github.com/TisonAdrien/tbx
cd tbx
cargo install --path crates/tbx-cli --locked
```

Depuis un checkout local, pour simplement lancer le binaire sans l'installer :

```bash
cargo run -- --help
```

## Avec Cargo (git)

```bash
cargo install --git https://github.com/TisonAdrien/tbx
```

## Intégration shell et pages de manuel

```bash
tbx completions bash    # ou zsh, fish, powershell, elvish
tbx man                 # page de manuel de premier niveau
tbx man img resize      # page d'une sous-commande
```

## Vérifier l'installation

```bash
tbx --version
tbx doctor
tar -xzf <(tbx completions bash) # exemple : recharge les complétions
```

`tbx doctor` détecte les binaires externes optionnels (Whisper, Tesseract,
poppler, yt-dlp, navigateurs, age, zstd, git, pandoc…), l'espace disque, les
variables d'environnement et les index locaux.

## Dépendances externes optionnelles

Le binaire `tbx` ne les embarque pas : chaque wrapper échoue clairement s'il
manque, et les autres outils continuent de fonctionner. Pour leur installation
sur macOS, Linux/UNIX et Windows, voir
[Dépendances externes](dependencies.md).

| Outil | Binaires externes | Repli si absent |
|---|---|---|
| `img optimize` | `cwebp` (chemin surchargeable via `TBX_CWEBP`) | WebP sans perte |
| `audio transcribe`, `meeting` | `whisper-cli` / `whisper-cpp` / `whisper` | Erreur explicite |
| `pdf to-img`, `pdf ocr` | `pdftoppm` ou `mutool` ; `ocrmypdf` ou `tesseract` | Erreur explicite |
| `doc to-md` | `pandoc`, `markitdown`, `docling` (moteurs optionnels) | Moteur natif |
| `media fetch` | `yt-dlp` | Erreur explicite |
| `web screenshot` | Chromium headless ; Playwright pour `--full-page` / `--selector` | Erreur explicite |
| `archive` | `age` pour le chiffrement, `zstd` pour TAR.ZST | Erreur explicite |

## Configuration IA

Par défaut, `tbx` contacte **Ollama** sur `http://localhost:11434`. Les
variables suivantes permettent de changer de provider ou de modèle :

| Variable | Rôle |
|---|---|
| `TBX_AI_PROVIDER` | `ollama` (défaut) ou `openai` |
| `TBX_AI_MODEL` | modèle de chat |
| `TBX_AI_BASE_URL` | endpoint du provider |
| `TBX_AI_API_KEY` | clé pour un provider compatible OpenAI |
| `TBX_AI_TIMEOUT` | délai d'attente en secondes (défaut 120) |
| `OLLAMA_HOST` / `OLLAMA_MODEL` | réglages Ollama |
| `OPENAI_BASE_URL` / `OPENAI_API_KEY` | réglages OpenAI-compatible |

Les outils IA acceptent aussi `--provider`, `--model`, `--base-url` et
`--timeout`. Pour interdire tout appel hors machine locale, utilisez
`--local-only` (disponible sur les commandes IA).
