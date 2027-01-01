# Médias, réseau et web

## `audio transcribe` — transcription locale

```bash
tbx audio transcribe --model ~/models/ggml-base.bin talk.mp3
tbx audio transcribe --model base --engine whisper talk.mp3
tbx audio transcribe --model ~/models/ggml-base.bin -o talk.txt --apply talk.mp3
tbx audio transcribe --model ~/models/ggml-base.bin --json talk.mp3
```

Détecte `whisper-cli`, `whisper-cpp` ou `whisper` ; `TBX_WHISPER_BIN` et
`TBX_WHISPER_MODEL` surchargent les chemins. La transcription n'écrit un
fichier qu'avec `-o` et `--apply`.

## `meeting` — compte rendu de réunion

```bash
tbx meeting --srt meeting.srt --summary --chapters --actions \
  --apply -o meeting-notes/ recording.m4a
```

- Transcrit audio ou vidéo, puis produit `notes.md` et `notes.json` dans `-o`.
- `--summary`, `--chapters`, `--actions` demandent une analyse IA
  (provider `--provider`, modèle `--ai-model`).
- `--srt` écrit des sous-titres ; `--translate LANG` produit une traduction.
- `--checkpoint` / `--resume` permettent de reprendre une transcription ou de
  réutiliser les résultats IA ; `--diarize` nécessite un moteur optionnel.
- `--apply` est requis pour lancer Whisper, les requêtes IA et écrire les
  sorties.

## `media fetch` — vidéos et sous-titres

```bash
tbx media fetch "https://exemple.fr/video" -o downloads/ --subtitles --apply
tbx media fetch URL --audio-only --apply
tbx media fetch URL --format "bv*+ba/b" --apply
```

S'appuie sur `yt-dlp` (`--yt-dlp-bin` ou `TBX_YTDLP_BIN`). Sans `--apply`, seul
l'aperçu est affiché. `--no-playlist` télécharge une seule vidéo même pour une
URL de playlist ; `--cookies` sert aux contenus authentifiés ; `--subtitles` et
`--sub-langs` récupèrent les sous-titres.

## `web screenshot` — capture de page

```bash
tbx web screenshot https://example.com -o page.png --apply
tbx web screenshot https://example.com -o page.pdf --apply
tbx web screenshot https://example.com -o full.png --full-page --apply
tbx web screenshot https://example.com -o card.png --selector '#app' --apply
```

Utilise un Chromium headless ; `--full-page` et `--selector` passent par
Playwright, qui doit être installé. Sans `--apply`, la capture n'est pas écrite.

## `web linkcheck` — vérification des liens

```bash
tbx web linkcheck https://example.com
tbx web linkcheck https://example.com --same-domain --anchors
tbx web linkcheck https://example.com --json
```

Vérifie les statuts HTTP et, avec `--anchors`, les ancres internes. Le code de
sortie est non nul si un lien est cassé ; le mode `--json` fournit le détail.

## `download` — téléchargement parallèle et reprise

```bash
tbx download https://example.com/a.zip -o downloads/
tbx download -j 8 url1 url2 -o downloads/
tbx download --json url1
tbx download --dry-run url1
```

- Reprise HTTP `Range` à partir de la taille locale existante ; `--overwrite`
  repart de zéro.
- `-j` règle le parallélisme.
- `--dry-run` évite tout accès réseau et toute écriture.
- En `--json`, un objet par URL : `{"url","path","bytes","status"}`.

## `serve` — serveur HTTP local

```bash
tbx serve ./site
tbx serve ./site --port 8080 --spa --cors
tbx --json serve ./site
```

- Écoute sur `127.0.0.1` par défaut (`--bind` pour changer).
- `--port 0` choisit un port libre.
- `--spa` renvoie l'index pour les chemins inconnus ; `--index` change le nom
  de l'index ; `--cors` ajoute des en-têtes permissifs.
- Sans `--json`, les requêtes sont journalisées sur la sortie standard.
