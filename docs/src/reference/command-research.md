# Recherche — commandes à ajouter à tbx

**Date :** 2027-01-01  
**Statut :** recherche / backlog — les quinze priorités de la phase 5 sont implémentées ; le reste constitue le catalogue à prioriser.
**Objet :** identifier les commandes qui simplifient des tâches répétitives ou pénibles, y compris des cas rares à forte valeur, avec ou sans IA.

> Objectif rappelé par l'utilisateur : « simplifier les tâches répétitives et/ou lourdes sans grande valeur ajoutée. Ajouter l'IA à ces process pour en faire un gain de valeur exponentiel facilement. »

Les priorités principales sont reprises dans le backlog de [PROJECT.md](https://github.com/TisonAdrien/tbx/blob/main/PROJECT.md).

---

## 1. Résumé exécutif

tbx a déjà couvert les fondations (fichiers, images, données, IA, médias, PDF, recherche, serveur, téléchargement). Les gains les plus importants ne viennent pas d'un nouveau moteur généraliste, mais de **deux familles de commandes** :

1. **Comprendre les documents et les médias** : transformer PDF, Office, audio et vidéo en texte structuré, puis en données exploitables.
2. **Fiabiliser l'IA** : preuves, schémas, contrôles déterministes, drapeaux de relecture, checkpoints, cache et mode local.

Le marché est déjà encombré sur deux axes : les **wrappers IA génériques** (mods, llm, etc.) et les **outils Unix spécialisés** (grep, find, jq, ffmpeg…). tbx ne doit pas les recopier. Sa différenciation doit être :

- **local-first par défaut** (Ollama, OpenAI-compatible, aucun envoi implicite) ;
- **safe by default** (`--apply`, aperçu, conflits, jamais d'écrasement silencieux) ;
- **sortie uniforme** (JSONL, `--json`, codes de sortie stables) ;
- **IA vérifiable** (citation de la source, validation, revue humaine) ;
- **composition** : une commande peut en appeler une autre, avec des checkpoints et de la reprise.

### Les 15 priorités proposées

| # | Commande | Priorité | IA | Pourquoi |
|---:|---|:---:|:---:|---|
| 1 | `tbx doc to-md` | S | optionnelle | Le plus grand chaînon manquant : PDF, DOCX, PPTX, XLSX, HTML, EPUB, e-mails → Markdown/JSON. Alimente `search`, `ai extract` et les LLM. |
| 2 | `tbx ai extract` (avec preuves + contrôles) | S | cœur | Extraction de factures, reçus, contrats, formulaires vers JSON/CSV avec citation, validation et `needs_review`. |
| 3 | `tbx search` : adaptateurs + hybride | S | cœur | PDF, Office, archives, Git, SQLite, notebooks ; BM25 + embeddings ; emplacements de source. |
| 4 | `tbx ai prompt` / `tbx ai chat` | S | cœur | Socle générique pour tous les usages IA : stdin, fichiers, schémas JSON, cache, historique, mode local. |
| 5 | `tbx doctor` + `tbx ai check` | S | outil | Diagnostic des binaires externes, providers, modèles et capacités (vision, JSON, embeddings). |
| 6 | `tbx checksum` | S | non | Manifestes de hachage, vérification, détection de corruption. Peu coûteux, très fiable. |
| 7 | Suite `tbx pdf` (`extract`, `to-img`, `img-to-pdf`, `ocr`, `sanitize`) | S/A | partielle | Compléter merge/split/compress avec extraction, images et OCR ; cas très fréquents. |
| 8 | `tbx img similar` / dedupe perceptuel | A | optionnelle | Le catalogue mentionne « hash + perceptuel » pour dedupe, mais l'implémentation actuelle est un hash de contenu. Trou réel. |
| 9 | `tbx meeting` (ou `audio notes`) | A | cœur | Transcription → résumé, chapitres, actions, SRT, traduction. Chaîne IA à forte valeur. |
| 10 | `tbx archive` complet | A | non | Extraction sûre, vérification, création ; option chiffrement/provenance. Les erreurs de chemins sont dangereuses. |
| 11 | `tbx data` (`query`, `diff`, `validate`) | A | non | CSV/JSON/JSONL/SQLite : requêtes SQL, comparaison structurelle, validation de schéma. |
| 12 | `tbx media fetch` + `tbx web screenshot` / `linkcheck` | A | non | Récupération de médias, captures de pages et contrôle de liens ; compléments naturels à `download` et `serve`. |
| 13 | `tbx schema` (+ `tbx mcp` ensuite) | A | non | Rendre tbx découvrable par les agents/LLM ; manifeste des commandes et des garde-fous. |
| 14 | `tbx einvoice validate` / `export` | A | partielle | Validation et export XRechnung, Peppol, Factur-X : cas rare, pénible, à forte valeur en Europe. |
| 15 | `tbx batch` / files de travaux avec reprise | A | optionnelle | Exécuter une même commande sur des milliers de fichiers avec checkpoint, reprise et rapport. |

**Quick wins** (fort impact, effort contenu) : `doctor`, `checksum`, `img metadata`/`strip-exif`, `img similar`, `pdf extract`, `data diff`, `ai prompt`, `schema`, `web linkcheck`, `doc to-md` en version Rust de base.

**Moonshots** (plus longs, différenciateurs) : `ai extract` avec preuves et contrôles, `search` hybride multi-conteneurs, `meeting`, `archive` vérifié/chiffré, `einvoice`, `mcp`.

**À corriger d'abord** : le catalogue indique `dedupe — hash + perceptuel pour images`, mais l'outil actuel ne fait qu'un hash de contenu. Soit corriger la note, soit implémenter le perceptuel via `img similar`.

---

## 2. Méthode et sources

La recherche a combiné :

- les listes de référence [awesome-modern-cli](https://github.com/thegdsks/awesome-modern-cli) (290+ outils, 45 catégories) et [awesome-cli-apps](https://github.com/agarrharr/awesome-cli-apps) ;
- les projets de référence sur les documents et l'IA : [MarkItDown](https://github.com/microsoft/markitdown), [Docling](https://github.com/docling-project/docling), [mods](https://github.com/charmbracelet/mods), [llm](https://github.com/simonw/llm) ;
- des projets plus récents ou spécialisés : [tinydoc](https://pypi.org/project/tinydoc/), [docket-idp](https://pypi.org/project/docket-idp/), [StringZilla CLI](https://github.com/ashvardanian/StringZilla-CLI), [qsv](https://github.com/jqnatividad/qsv), [rga](https://github.com/phiresky/ripgrep-all), [age](https://man.archlinux.org/man/age.1.en), [OCRmyPDF](https://ocrmypdf.readthedocs.io/), [fbz](https://pypi.org/project/fbz/), [Docmax](https://pypi.org/project/Docmax/), [mediascribe](https://pypi.org/project/mediascribe/), [pdfnative-cli](https://pdfnative.dev/playgrounds/cli.html), [tardigrade](https://github.com/gnathoi/tardigrade), [max-cli](https://pypi.org/project/max-cli/) ;
- une revue du catalogue existant de tbx ([PROJECT.md](https://github.com/TisonAdrien/tbx/blob/main/PROJECT.md)).

Grille d'évaluation : utilité (fréquence × douleur), rareté (cas rare mais coûteux), adéquation à tbx, levier IA, risque de mise en œuvre, dette de dépendance.

Les sources sont des projets tiers ; leurs chiffres et fonctionnalités peuvent évoluer. Les licences et les poids des dépendances doivent être vérifiés avant intégration.

---

## 3. Ce que le marché enseigne

| Domaine | Outils représentatifs | Leçon pour tbx |
|---|---|---|
| Documents | MarkItDown, Docling, OCRmyPDF, pdfnative-cli, Docmax | Le « document → Markdown/JSON » est un besoin massif, mais la fidélité (tableaux, mise en page, OCR) est difficile. Une architecture **noyau Rust + moteurs externes optionnels** est plus réaliste qu'un moteur unique. |
| Extraction IA | tinydoc, docket-idp | Le JSON seul ne suffit pas. Les projets qui montent ajoutent **preuves, confiance, contrôles arithmétiques et relecture**. C'est le vrai différenciateur d'un extraction fiable. |
| Recherche | rga, StringZilla, qsv | La recherche utile est **multi-conteneurs** : PDF, archives, Office, Git, SQLite, notebooks, avec emplacement de source. Le sémantique seul ne remplace pas le textuel exact. |
| IA générique | mods, llm | L'espace est mature et concurrentiel ; mods a annoncé son arrêt. tbx doit vendre **l'intégration aux fichiers, la sécurité et la reproductibilité**, pas un simple chat. |
| Données | qsv | Les utilisateurs veulent SQL, jointures, déduplication, validation, profilage sans quitter le terminal. Pas besoin de tout refaire : cibler les opérations sûres et scriptables. |
| Médias | mediascribe, whisper | La transcription est un point d'entrée ; la valeur est dans la chaîne **transcription → résumé → chapitres → actions → sous-titres**. |
| Archives / sécurité | fbz, tardigrade, age | Les cas rares (chiffrement, intégrité, déduplication, reprise) justifient un outil dédié s'il est **sûr par défaut**. |
| Automatisation | max-cli | Les traitements par lot avec **checkpoint, reprise, parallélisme et rapport** sont un besoin réel des workflows IA. |
| Images | deltas perceptuels | Le hash de contenu ne détecte pas les quasi-doublons (redimensionnés, recompressés). Un outil dédié ou un mode perceptuel est attendu. |

---

## 4. Les 15 priorités en détail

### 4.1 `tbx doc to-md` — documents vers Markdown

**Commande cible :**

```text
tbx doc to-md <paths...> -o out/ [--recursive] [--ext pdf,docx,pptx,xlsx,html,epub,eml,ipynb]
          [--pages 1-20] [--engine auto|native|pandoc|markitdown|docling]
          [--assets] [--ocr] [--json] [--apply]
```

**Pourquoi :** c'est l'entrée manquante de presque toutes les chaînes LLM. Un PDF ou un DOCX illisible pour un modèle doit devenir du Markdown propre, avec titres, tableaux, images et métadonnées.

**Fonctionnement proposé :**

- noyau Rust pour Markdown, texte, HTML, CSV, JSON, DOCX, XLSX, PPTX, EPUB ; PDF via extraction texte (avec avertissement si scanné) ;
- moteurs externes optionnels détectés par `doctor` (`pandoc`, `markitdown`, `docling`) ;
- `--ocr` pour les pages scannées, via Tesseract/OCRmyPDF ou le provider vision existant ;
- sortie Markdown + JSON de métadonnées (titre, auteur, pages, langue, source, moteur) ;
- `--assets` pour extraire les images ; `--pages` pour limiter ;
- `--apply` requis si `-o` existe, comme les autres outils ; sinon stdout.

**IA :** optionnelle, pour décrire les figures, réparer un tableau ou nettoyer le Markdown. Le cœur de l'outil reste déterministe.

**Risque :** la fidélité PDF (colonnes, tableaux, en-têtes/pieds) est un chantier sans fin. Il faut annoncer les limites, exposer le moteur utilisé et permettre un fallback.

**Antécédents :** MarkItDown (léger, formats bureautiques, images/audio via services hébergés), Docling (parsing avancé, layout, tableaux, OCR, export Markdown/HTML/JSON/WebVTT). Voir [MarkItDown](https://github.com/microsoft/markitdown) et [Docling](https://github.com/docling-project/docling).

### 4.2 `tbx ai extract` — extraction avec preuves et contrôles

**Commande cible :**

```text
tbx ai extract <paths...> --preset invoice|receipt|contract
          [--schema schema.json] [--format jsonl|csv] [-o result.jsonl]
          [--evidence] [--review] [--checkpoint .tbx/extract.state]
          [--resume] [--local-only] [--provider ollama] [--model ...]
```

**Pourquoi :** les factures, reçus, contrats et formulaires sont les cas où l'IA économise le plus de temps, mais aussi ceux où une hallucination coûte cher. Il faut un flux **extraction → preuve → validation → revue**.

**Fonctionnement proposé :**

1. extraire texte/OCR/page (réutiliser `doc to-md` et `pdf ocr`) ;
2. découper par page ou section, avec source et numéro de page ;
3. demander au modèle un JSON conforme au schéma ;
4. vérifier les champs et les totaux (`sous-total + taxe = total`), dates, IBAN, TVA, cohérence de devise ;
5. conserver pour chaque champ la citation source (et la bbox OCR si disponible) ;
6. marquer `needs_review` sans faire échouer tout le lot ;
7. écrire un checkpoint et permettre `--resume`.

**IA :** cœur, mais toujours encadrée par des validateurs déterministes. Le résultat doit indiquer provider, modèle, version de prompt et mode (local/hébergé).

**Précédents :** TinyDoc (extraction de reçus/factures avec preuves et revue), Docket (extraction typée, contrôles, export e-invoice). Voir [tinydoc](https://pypi.org/project/tinydoc/) et [docket-idp](https://pypi.org/project/docket-idp/).

**Risque :** promettre une précision de « production » ; les modèles locaux varient fortement. Prévoir un jeu d'évaluation et un mode revue systématique pour les lots sensibles.

### 4.3 `tbx search` — adaptateurs et recherche hybride

**Cible :** étendre le `search` sémantique existant.

- indexer PDF, DOCX, PPTX, XLSX, HTML, EPUB, e-mails, notebooks, archives, Git et bases SQLite ;
- conserver l'emplacement : chemin, page, ligne, offset, commit, table/colonne ;
- ajouter FTS5 (BM25) à la recherche par embeddings et fusionner les scores (RRF) ;
- index incrémental par hash de contenu (blake3) ;
- filtres `--type`, `--ext`, `--path`, `--since`, `--git-revision` ;
- réponses `search --answer` avec citations et extraits.

**IA :** embeddings pour le sémantique ; BM25 et extraction de texte restent déterministes.

**Précédents :** rga (adaptateurs PDF/Office/archives/SQLite, cache d'extraction) et StringZilla (recherche dans gzip/zstd/tar/zip/SQLite/Git/notebooks, avec localisation). Voir [rga](https://github.com/phiresky/ripgrep-all) et [StringZilla CLI](https://github.com/ashvardanian/StringZilla-CLI).

**Risque :** modèles d'embeddings et changements de dimension ; prévoir migration de la base, métadonnées de modèle et re-indexation.

### 4.4 `tbx ai prompt` et `tbx ai chat`

**Cible :**

```text
tbx ai prompt "Résume ce fichier" -f notes.md --schema resume.json --provider ollama
tbx ai chat [--session <id>] [--continue] [--files ...] [--log .tbx/ai.sqlite]
```

**Pourquoi :** aujourd'hui l'IA est saupoudrée dans `img rename-ai`, `img alt-text`, `ocr`, `ai extract`, etc. Un socle générique évite de dupliquer la logique de prompt, de sortie structurée, de cache, de timeout et de gestion des providers.

**Fonctionnement proposé :**

- stdin/fichiers en entrée, texte ou JSON structuré en sortie ;
- schéma JSON, templates de prompt, rôles, température, limite de tokens ;
- cache par hash (prompt + modèle + paramètres + contenu) ;
- historique SQLite optionnel, avec quels fichiers ont été envoyés ;
- `--print-request` pour auditer ce qui part chez le provider ;
- `--local-only` pour refuser une URL non locale ;
- streaming si le provider le permet.

**Antécédents :** mods (pipeline stdin → LLM → stdout, rôles, MCP ; projet arrêté), llm (prompts, historique SQLite, embeddings, extraction structurée, outils, templates). Voir [mods](https://github.com/charmbracelet/mods) et [llm](https://github.com/simonw/llm).

**Différenciation tbx :** fichiers et outils natifs, preuves, `--apply`, sortie JSONL.

### 4.5 `tbx doctor` et `tbx ai check`

**Cible :**

```text
tbx doctor [--json] [--offline]
tbx ai check --provider ollama --model llava --image --json
```

**Pourquoi :** tbx dépend de binaires optionnels (`cwebp`, `whisper-cli`, `ffmpeg`, `tesseract`, `pdftotext`…) et de providers IA dont les capacités varient. Un diagnostic unique évite des erreurs incompréhensibles.

**Fonctionnement proposé :**

- version de tbx, OS/arch, config active et provenance (flag > env > config > défaut) ;
- binaires détectés et versions ;
- connectivité provider, présence de clé (sans l'afficher), liste des modèles ;
- capacités : chat, vision, JSON, embeddings, outils ;
- test minimal optionnel : un prompt, une petite image, un embedding ;
- chemins d'index SQLite, permissions, espace disque ;
- sortie lisible + JSONL.

**IA :** outil de diagnostic, pas de génération. `ai check` peut réellement appeler le provider pour tester une capacité.

**Cas concret :** `deepseek-r1` n'accepte pas les images ; `doctor`/`ai check` doivent le dire avant que l'utilisateur ne perde du temps. Voir [Ollama](https://ollama.com/) pour `/api/show` et les capacités des modèles.

### 4.6 `tbx checksum`

**Cible :**

```text
tbx checksum create [--algo blake3|sha256] -o CHECKSUMS <paths...>
tbx checksum verify CHECKSUMS [--json] [--root DIR]
tbx checksum audit <paths...> [--json]
```

**Pourquoi :** `hash` calcule un hash, mais ne gère ni les manifestes, ni la vérification, ni la détection de corruption. C'est un outil simple, fiable, utile aux archives, aux transferts et aux sauvegardes.

**Fonctionnement proposé :**

- format texte compatible `sha256sum -c` pour SHA-256, format JSON pour BLAKE3 ;
- parallélisme (rayon), streaming, fichiers volumineux ;
- audit : manquant / modifié / nouveau ;
- gestion des symlinks, fichiers cachés, exclusions `.tbxignore` ;
- codes de sortie distincts : OK, différences, erreur d'E/S.

**Précédents :** StringZilla SHA-256 manifest/check ; chkbit pour l'audit d'intégrité.

### 4.7 Suite `tbx pdf`

**Sous-commandes proposées :**

```text
tbx pdf extract doc.pdf [--pages 1-3] [--text|--images|--metadata|--tables] -o out/
tbx pdf to-img doc.pdf -o pages/ [--dpi 150] [--format png|jpeg|webp] [--pages 1-5]
tbx img-to-pdf cover.png pages/*.png -o book.pdf [--page-size a4|letter|auto]
tbx pdf ocr scan.pdf -o scan-ocr.pdf [--lang fra+eng] [--engine ocrmypdf|tesseract]
tbx pdf sanitize doc.pdf -o clean.pdf [--remove-metadata] [--remove-js] [--remove-attachments]
```

**Pourquoi :** merge/split/compress existent déjà, mais l'extraction, la conversion en images, l'OCR et le nettoyage sont les opérations les plus demandées. Les PDF scannés sont aussi les plus difficiles à indexer et à résumer.

**IA :** l'OCR peut être déterministe (Tesseract) ou passer par le provider vision en fallback ; `pdf ocr` doit produire un PDF **searchable** (couche texte), pas juste un fichier texte.

**Précédents :** OCRmyPDF (couche OCR, PDF/A), pdfnative-cli (render, fill, annotate, metadata, merge/split/extract, sign/verify, encrypt/decrypt), Docmax (merge/split/OCR/compress/convert/protect/sanitize/watermark/reorder). Voir [OCRmyPDF](https://ocrmypdf.readthedocs.io/), [pdfnative-cli](https://pdfnative.dev/playgrounds/cli.html), [Docmax](https://pypi.org/project/Docmax/).

**Risque :** taille des dépendance et fidélité. `lopdf` suffit pour des opérations simples ; l'OCR et les tableaux demandent des moteurs externes. Annoncer clairement ce qui est supporté.

### 4.8 `tbx img similar` et dedupe perceptuel

**Cible :**

```text
tbx img similar <paths...> [--recursive] [--threshold 8] [--json] [--apply] [--move-to DIR]
```

**Pourquoi :** le hash de contenu ne voit pas deux JPEG du même chat redimensionnés ou recompressés. Le perceptuel (dHash/pHash/aHash) rapproche ces quasi-doublons. Le catalogue PROJECT mentionne déjà « hash + perceptuel » pour dedupe, mais le code actuel ne fait que du contenu.

**Fonctionnement proposé :**

- hash perceptuel (dHash ou pHash) + Hamming distance ;
- groupes avec score, dimensions et chemins ;
- `--apply` avec les mêmes garde-fous que dedupe (garder le premier, déplacer/supprimer seulement avec confirmation) ;
- option expérimentale d'embeddings d'image (CLIP local) pour la similarité sémantique, séparée du perceptuel ;
- `--json` pour l'automatisation.

**IA :** optionnelle pour le sémantique ; le perceptuel est déterministe.

### 4.9 `tbx meeting` (notes de réunion)

**Cible :**

```text
tbx meeting recording.m4a --language fr [--diarize] [--summary] [--chapters]
             [--actions] [--srt out.srt] [--translate en] -o notes/
```

**Pourquoi :** la transcription existe déjà (`audio transcribe`), mais l'utilisateur veut souvent le compte rendu, les chapitres, les actions et les sous-titres. C'est une chaîne IA à très forte valeur, pas un simple wrapper Whisper.

**Fonctionnement proposé :**

- transcription via `whisper-cli` (existant) ;
- diarisation optionnelle si un moteur est disponible (sinon avertir, ne pas inventer) ;
- résumé et chapitres avec timestamps, actions avec responsable si détectable ;
- génération SRT, traduction optionnelle avec conservation des timings ;
- sortie Markdown + JSON ; checkpoint pour les longs fichiers ;
- `--local-only` pour la confidentialité des réunions.

**Précédents :** mediascribe (transcription, traduction, analyse, diarisation, SRT). Voir [mediascribe](https://pypi.org/project/mediascribe/).

### 4.10 `tbx archive`

**Cible :**

```text
tbx archive extract archive.zip -o out/ [--strip-components N] [--overwrite]
            [--apply] [--verify] [--encrypt-recipient ...]
tbx archive create [--format zip|tar|tar.zst] -o archive.tbz <paths...>
tbx archive list archive.zip
tbx archive verify archive.zip [--checksums]
```

**Pourquoi :** l'extraction d'archives est une opération à risque (path traversal, symlinks, bombes de décompression, collisions). Un outil tbx peut être plus sûr que `unzip`/`tar` tout en restant simple.

**Fonctionnement proposé :**

- rejet des chemins absolus, `..`, liens symboliques sortants, entrées spéciales ;
- limites configurables (taille, nombre d'entrées, profondeur) ;
- aperçu avant écriture, `--apply` ;
- vérification BLAKE3, manifeste ;
- option chiffrement compatible age, en laissant le chiffrement à `age` ou au crate correspondant.

**Précédents :** fbz (multi-codecs, sûreté, BLAKE3), tardigrade (archives chiffrées, dédupliquées, vérifiées), age (chiffrement moderne), ouch (compression/décompression multi-formats). Voir [fbz](https://pypi.org/project/fbz/), [tardigrade](https://github.com/gnathoi/tardigrade), [age](https://man.archlinux.org/man/age.1.en).

### 4.11 `tbx data`

**Cible :**

```text
tbx data query sales.csv "SELECT category, sum(amount) ..." --format json
tbx data diff old.csv new.csv --key id [--json]
tbx data validate data.json --schema schema.json [--json]
tbx data profile sales.csv [--json]
tbx data anonymize data.csv --columns email,name --strategy hash [--json]
```

**Pourquoi :** `convert` fait le passage de formats, mais les utilisateurs veulent requêter, comparer, valider et anonymiser. Sans devenir un tableur, quelques commandes couvrent les cas les plus fréquents.

**IA :** aucune pour les opérations de base ; `ai extract` peut produire des données structurées, et `ai summarize` peut expliquer un profil.

**Précédents :** qsv (très large : SQL, jointures, déduplication, profilage, validation, fetch, outils NLP), xsv, dasel. Voir [qsv](https://github.com/jqnatividad/qsv).

**Risque :** le périmètre peut exploser. Commencer par SQL sur CSV/JSON, diff et validate ; laisser les jointures, le profilage avancé et les connecteurs à plus tard.

### 4.12 `tbx media fetch`, `web screenshot`, `web linkcheck`

- `tbx media fetch <urls...>` : wrapper `yt-dlp` pour vidéos, playlists, sous-titres, audio seul ; détecter l'outil, ne pas l'embarquer ; `download` reste pour les HTTP directs. Précédent : yt-dlp.
- `tbx web screenshot <url>` : capture PNG/PDF via navigateur headless externe ; `--full-page`, viewport, attente, sélecteur. Précédent : pageres-cli.
- `tbx web linkcheck <url>` : vérifier liens et ancres, timeouts, redirections, filtre de domaine, sortie JSON ; complète `web-to-md`. Précédent : outils de link checking.
- `tbx web to-md` existe déjà : y ajouter la lecture d'articles et l'extraction de métadonnées (auteur, date, canonical), avec `--ai` optionnel pour le nettoyage.

### 4.13 `tbx schema` et `tbx mcp`

**Cible :**

```text
tbx schema --json                 # manifeste des commandes, arguments, défauts, sûreté
tbx mcp serve [--transport stdio] [--allow search,doc,ai] [--readonly]
```

**Pourquoi :** les agents IA (Claude Code, Codex, etc.) gagnent à découvrir les commandes et leurs garde-fous de façon machine-readable. Un manifeste `schema` est simple et immédiatement utile ; un serveur MCP est la suite logique pour appeler tbx sans shell.

**Garde-fous :**

- exposer par défaut les commandes en lecture seule ;
- allowlist explicite ;
- pas de commandes destructives sans `--apply` et confirmation ;
- logs d'audit ;
- transport local, pas de bind public.

**Différenciation :** tbx est déjà un CLI ; le rendre « agent-friendly » est un multiplicateur.

### 4.14 `tbx einvoice`

**Cible :**

```text
tbx einvoice validate invoice.xml [--format auto|xrechnung|peppol|factur-x|ubl|cii] [--json]
tbx einvoice export result.json --format xrechnung-ubl -o invoice.xml
```

**Pourquoi :** cas rare, mais très douloureux : une facture électronique mal formée est rejetée par le client ou la plateforme. L'extraction IA peut remplir les champs, mais l'export doit être validé et refusé si des champs sont en revue.

**Fonctionnement proposé :**

- validation XML et, si disponible, Schematron/XSD ;
- validation des champs obligatoires et des contrôles de base ;
- export UBL/CII/Factur-X/XRechnung/Peppol à partir d'un résultat `ai extract` validé ;
- ne jamais exporter un document `needs_review` sans `--force` explicite ;
- ne pas prétendre remplacer les validateurs officiels.

**Précédent :** docket-idp (validation et export XRechnung, Peppol, Factur-X). Voir [docket-idp](https://pypi.org/project/docket-idp/).

### 4.15 `tbx batch` / work queue

**Cible :**

```text
tbx batch run jobs.jsonl --jobs 4 --checkpoint .tbx/batch.state [--resume]
tbx batch status .tbx/batch.state
```

**Pourquoi :** les traitements IA ou médias prennent du temps et échouent parfois au milieu d'un lot. Il faut reprendre, ne pas refaire, et produire un rapport par élément. Les batchs de documents sont le cas d'usage typique.

**Fonctionnement proposé :**

- manifeste JSONL : commande tbx + arguments (sans shell), ou liste de fichiers avec une sous-commande tbx ;
- parallélisme, retry, timeout, ordre stable ;
- checkpoint par hash d'entrée, donc idempotent ;
- rapport JSONL et code de sortie 1 si des éléments échouent ;
- compatible avec `watch` et avec les phases précédentes.

**Précédents :** max-cli (plusieurs fichiers, jobs en arrière-plan, reprise). Voir [max-cli](https://pypi.org/project/max-cli/).

---

## 5. Catalogue étendu

Légende : **S** = à faire en priorité ; **A** = à planifier ; **B** = niche utile ; **C** = à éviter ou reporter.  
**IA** : `—` aucune, `opt.` optionnelle, `cœur` centrale.  
**Statut** : `nouveau`, `extension`, `déjà au catalogue`.

### 5.1 Documents, PDF, bureautique

| Commande | Prio | IA | Statut | Apport |
|---|:---:|:---:|---|---|
| `doc to-md` | S | opt. | nouveau | PDF/DOCX/PPTX/XLSX/HTML/EPUB/EML/notebook → Markdown + JSON. |
| `ai extract` | S | cœur | déjà au catalogue, à muscler | Schéma, preuves, contrôles, `needs_review`. |
| `pdf extract` | S | — | nouveau | Texte, images, métadonnées, tables ; `--pages`. |
| `pdf to-img` | S | — | déjà au catalogue | Pages → PNG/JPEG/WebP, DPI, plage. |
| `img-to-pdf` | S | — | déjà au catalogue | Images → PDF, ordre, format de page. |
| `pdf ocr` | A | opt. | déjà au catalogue | OCR searchable, langues, fallback vision. |
| `pdf sanitize` | A | — | nouveau | Supprimer métadonnées, JS, pièces jointes, liens actifs. |
| `pdf metadata` | A | — | nouveau | Lire/écrire titre, auteur, sujet, mots-clés. |
| `pdf rotate` | B | — | nouveau | Rotation par page/plage. |
| `pdf reorder` | B | — | nouveau | Réordonner/supprimer/insérer des pages. |
| `pdf watermark` | B | — | nouveau | Texte/image, position, transparence, tuile. |
| `pdf sign` / `verify` | B | — | nouveau | Signature cryptographique, vérification. |
| `pdf pdfa` | B | — | nouveau | Conversion PDF/A via Ghostscript. |
| `pdf compare` | B | opt. | nouveau | Diff texte/visuel entre deux PDF. |
| `einvoice validate` / `export` | A | opt. | nouveau | XRechnung, Peppol, Factur-X, contrôle avant envoi. |
| `doc compare` | B | opt. | nouveau | Comparaison de versions de documents. |
| `doc redact` | A | opt. | extension de `redact` | Suppression réelle du texte, pas seulement visuelle. |
| `pdf form-fill` | B | — | déjà au catalogue | Remplissage via CSV/JSON. |

### 5.2 Recherche, connaissance et code

| Commande | Prio | IA | Statut | Apport |
|---|:---:|:---:|---|---|
| `search` + adaptateurs | S | cœur | extension | PDF/Office/archives/Git/SQLite/notebooks, localisation. |
| `search` hybride | S | cœur | extension | BM25 + embeddings, RRF, filtres. |
| `ask` / `ai chat --files` | A | cœur | nouveau | Questions sur corpus indexé, avec citations. |
| `code outline` | A | — | nouveau | Titres, fonctions, classes, signatures, positions. |
| `code pack` | A | opt. | nouveau | Contexte LLM par fichier/dossier, budget de tokens, .gitignore. |
| `repo map` | B | opt. | nouveau | Carte compacte d'un dépôt pour un agent. |
| `web to-md` | A | opt. | déjà au catalogue | Article → Markdown propre. |
| `rss` / `feed` | C | — | nouveau | Lecture de flux RSS/Atom ; hors cœur. |
| `sitemap` | C | — | nouveau | Extraction/génération de sitemap ; hors cœur. |
| `search` exact (grep multi-conteneurs) | A | — | extension de `search` | Alternative à rga/StringZilla pour les documents. |

### 5.3 Données, fichiers et automatisation

| Commande | Prio | IA | Statut | Apport |
|---|:---:|:---:|---|---|
| `checksum` | S | — | nouveau | Manifestes, vérification, audit d'intégrité. |
| `archive` (extract/create/verify) | A | — | déjà au catalogue, à compléter | Extraction sûre, vérification, chiffrement optionnel. |
| `doctor` | S | outil | nouveau | Diagnostics binaires, providers, modèles, config. |
| `config` | A | — | nouveau | Config persistante, précédence flag > env > fichier. |
| `batch` | A | opt. | nouveau | File de travaux, reprise, checkpoints, retries. |
| `share` | B | — | nouveau | Partage temporaire fichier/dossier via HTTP + QR, token, TTL. |
| `data query` | A | — | nouveau | SQL sur CSV/JSON/JSONL. |
| `data diff` | A | — | nouveau | Diff par clé, sortie JSON/CSV. |
| `data validate` | A | — | nouveau | JSON Schema / schéma CSV. |
| `data profile` | B | — | nouveau | Statistiques de colonnes. |
| `data anonymize` | B | — | nouveau | Pseudonymisation/hash déterministe. |
| `sbom` | B | — | nouveau | Inventaire de dépendances, licences, versions. |
| `license-scan` | B | — | nouveau | Audit de licences de projet. |
| `watch` | A | opt. | déjà au catalogue | Déclencheur sur arrivée/modification. |
| `parallel` / `pipeline` | A | opt. | déjà au catalogue | Exécution et chaînage. |
| `sync` / `backup` | C | — | hors périmètre | Ne pas réécrire restic/rclone ; wrapper éventuel. |
| `shred` / secure delete | C | — | nouveau | Peu fiable sur SSD/APFS ; ne pas promettre. |

### 5.4 Images

| Commande | Prio | IA | Statut | Apport |
|---|:---:|:---:|---|---|
| `img similar` | A | opt. | nouveau | dHash/pHash, quasi-doublons, seuil de Hamming. |
| `dedupe --perceptual` | A | opt. | extension | Compléter le dédupe contenu actuel. |
| `img metadata` / `img strip-exif` | A | — | nouveau / déjà au catalogue | Lire, supprimer GPS, miniatures, EXIF sensible. |
| `img compare` | B | opt. | nouveau | SSIM/diff pixel, image de différence. |
| `img qr` | B | — | nouveau | Décoder QR/codes-barres depuis une image. |
| `img upscale` | B | opt. | nouveau | Upscale local/externe ; optionnel, lourd. |
| `img background-remove` | B | opt. | nouveau | Détourage via modèle local/externe. |
| `img palette` | C | — | nouveau | Palette/dominantes ; niche. |
| `img convert` | A | — | déjà au catalogue | WebP/AVIF ; activer AVIF si `avifenc`/feature. |
| `img watermark` | B | — | déjà au catalogue | Filigrane en lot. |
| `img contact-sheet` | B | — | déjà au catalogue | Planche de miniatures. |
| `img tag-ai` | B | cœur | déjà au catalogue | Tags zero-shot. |
| `img favicon` | B | — | déjà au catalogue | Jeu de favicons. |

### 5.5 Médias (audio/vidéo)

| Commande | Prio | IA | Statut | Apport |
|---|:---:|:---:|---|---|
| `meeting` / `audio notes` | A | cœur | nouveau | Transcription → résumé, chapitres, actions, SRT. |
| `audio diarize` | A | cœur | nouveau | Séparation des locuteurs ; dépend du moteur. |
| `audio chapters` | A | cœur | nouveau | Chapitres horodatés. |
| `audio tts` | B | cœur | nouveau | Synthèse vocale locale/externe. |
| `audio summarize` | A | cœur | nouveau | Résumé d'un transcript ou d'un fichier audio. |
| `srt` | A | opt. | déjà au catalogue | Fusion, décalage, split, conversion, traduction. |
| `video compress` | A | — | déjà au catalogue | Presets web/archive via ffmpeg. |
| `video trim` | A | — | nouveau | Coupe par timestamp. |
| `video thumbnail` | B | — | nouveau | Vignette/contact sheet. |
| `video transcribe` | A | cœur | nouveau | Transcription directe d'une vidéo. |
| `video extract-audio` | A | — | déjà au catalogue (`audio extract`) | Extraction de piste audio. |
| `video gif` | B | — | déjà au catalogue | Extrait → GIF. |
| `video concat` | B | — | nouveau | Concaténation de clips. |
| `video burn-subtitles` | B | — | nouveau | Incruster/traduire des sous-titres. |
| `media info` | B | — | nouveau | ffprobe : pistes, codecs, durée, bitrate. |
| `media fetch` | A | — | nouveau | Wrapper yt-dlp : vidéos, playlists, sous-titres. |
| `audio normalize` | B | — | déjà au catalogue | Loudness. |

### 5.6 Web, réseau, partage

| Commande | Prio | IA | Statut | Apport |
|---|:---:|:---:|---|---|
| `web screenshot` | A | — | nouveau | Capture PNG/PDF via navigateur headless. |
| `web linkcheck` | A | — | nouveau | Liens/ancres, redirections, timeouts. |
| `web to-md` | A | opt. | déjà au catalogue | Article → Markdown. |
| `web pdf` | B | — | nouveau | Page → PDF. |
| `dns` | B | — | déjà au catalogue | Lookups. |
| `port-scan` | B | — | déjà au catalogue | Scan local/réseau. |
| `share` | B | — | nouveau | Partage temporaire via HTTP + QR. |
| `http` / replay | C | — | nouveau | Client HTTP riche ; déjà couvert par `download`/curl. |

### 5.7 IA, agents et développement

| Commande | Prio | IA | Statut | Apport |
|---|:---:|:---:|---|---|
| `ai prompt` | S | cœur | nouveau | Prompt générique, schéma, cache, stdin/fichiers. |
| `ai chat` | A | cœur | nouveau | Conversation, sessions, fichiers, citations. |
| `ai check` | S | outil | nouveau | Teste provider/modèle et capacités. |
| `ai log` / cache | B | outil | nouveau | Historique, coûts, cache, reprise. |
| `ai extract` | S | cœur | déjà au catalogue, à muscler | Preuves + contrôles. |
| `ai summarize` | A | cœur | déjà au catalogue | Résumés de transcripts/articles. |
| `ai translate` | A | cœur | déjà au catalogue | Markdown/SRT, timings préservés. |
| `ai classify` | B | cœur | nouveau | Classement par labels, JSON. |
| `ai test` | B | cœur | nouveau | Génération de tests, sortie stdout/patch, pas d'écrasement. |
| `ai changelog` / `release-notes` | B | cœur | nouveau | Depuis l'historique Git. |
| `ai pr` / `ai issue` | B | cœur | nouveau | Résumé de PR/issue, brouillon. |
| `ai commit` | B | cœur | déjà au catalogue | Message depuis le diff stagé. |
| `ai diff-review` | A | cœur | déjà au catalogue | Revue de diff. |
| `ai explain` | A | cœur | déjà au catalogue | Erreurs, logs, code. |
| `ai codegen` | B | cœur | déjà au catalogue | Description → script testable. |
| `ai organize` | B | cœur | déjà au catalogue | Plan de rangement, dry-run. |
| `ai redact` | A | cœur | déjà au catalogue | Détection PII/visages, avec contrôle déterministe. |
| `ai embed` | B | cœur | nouveau | Débogage d'embeddings, similarité. |
| `code outline` / `code pack` | A | opt. | nouveau | Contexte structuré pour LLM. |
| `schema` | A | — | nouveau | Manifeste machine-readable. |
| `mcp` | B | — | nouveau | Serveur MCP local, tools en allowlist. |

### 5.8 Sécurité et conformité

| Commande | Prio | IA | Statut | Apport |
|---|:---:|:---:|---|---|
| `secrets-scan` | A | opt. | déjà au catalogue | Regex/entropie, historique Git, allowlist. |
| `redact` | A | opt. | déjà au catalogue | Suppression réelle, images, métadonnées. |
| `encrypt` / `decrypt` | A | — | déjà au catalogue | Compatible age/rage, clés SSH/passphrase. |
| `ssh-keygen` | B | — | déjà au catalogue | Génération de clés. |
| `self-signed` | B | — | déjà au catalogue | Certificats de dev. |
| `sbom` | B | — | nouveau | Inventaire dépendances/licences. |
| `license-scan` | B | — | nouveau | Audit de licences. |
| `c2pa` / provenance | B | — | nouveau | Vérifier/supprimer les métadonnées de provenance. |
| `malware-hash` | C | — | nouveau | Requête API externe ; hors périmètre local-first. |
| `pdf sign` / `verify` | B | — | nouveau | Signatures cryptographiques. |

---

## 6. Patterns transverses à adopter

1. **Preuves avant confiance.** Pour toute sortie IA structurée : citation source (page, ligne, bbox OCR), champ par champ si possible. Ne pas inventer de « confiance » si elle n'est pas calibrée.
2. **Contrôles déterministes.** Les modèles proposent, le code vérifie : dates, totaux, TVA, IBAN, schémas, cohérence de devise, lignes de tableau. Un contrôle échoué → `needs_review`, pas une exception silencieuse.
3. **Revue explicite.** Distinguer `failed`, `needs_review`, `succeeded`. Un code de sortie dédié (par exemple 3) ou un fichier de review, et `--strict` pour transformer les revues en échec.
4. **Modèles et prompts versionnés.** Enregistrer provider, modèle, version de prompt, paramètres, date et hash des entrées. Le cache et la reproductibilité en dépendent.
5. **Checkpoint et reprise.** Tout traitement long (AI extract, audio, PDF OCR, batch) doit être idempotent et reprenable.
6. **Local-first strict.** Aucun envoi réseau sans provider explicite ; `--local-only` refuse une URL non locale ; afficher la destination ; ne jamais journaliser les clés.
7. **Prompt injection.** Un document est une donnée non fiable : ne jamais laisser son contenu déclencher des commandes, des outils ou des écritures. L'IA propose, tbx valide et l'utilisateur applique.
8. **Sécurité des chemins.** Archive, serve, download, extraction de documents : rejeter `..`, chemins absolus, symlinks sortants, collisions ; limiter taille/profondeur ; ne pas écraser sans `--overwrite`/`--apply`.
9. **Composition.** Chaque commande doit pouvoir lire stdin, écrire stdout, exposer `--json` et déléguer à une autre commande.
10. **Dépendances externes optionnelles.** Détecter, afficher la version, donner la commande d'installation, et prévoir un fallback pur Rust ou une erreur claire. Ne pas embarquer ffmpeg/Tesseract/Whisper dans le binaire.
11. **Modèles multiples.** Un provider ne doit pas être condamné à un seul modèle : chat, vision, embeddings, OCR et transcription ont souvent des modèles différents. `ai-core` doit modéliser ces rôles.
12. **Sorties stables.** Trier les résultats, inclure les chemins, tailles, hashes, emplacements ; versionner le schéma JSON ; séparer données et logs.
13. **Fichiers temporaires.** Écrire à côté de la cible, `fsync` si nécessaire, renommer atomiquement, nettoyer en cas d'erreur, jamais de `/tmp` pour les gros fichiers si un autre disque convient.
14. **Windows/macOS/Linux.** Tester les chemins longs, caractères réservés, symlinks, permissions, CRLF, Unicode ; les noms de fichiers générés doivent rester valides sur Windows.
15. **Évaluation.** Chaque outil IA doit avoir un petit jeu de fixtures et un test de régression ; les benchmarks externes ne sont pas des preuves de production.

---

## 7. Séquencement proposé

Ce découpage est une proposition de backlog, pas un engagement de roadmap. Il se place après les phases déjà marquées DONE dans PROJECT.md.

### Étape 0 — Fondations et dette

- `doctor`, `ai check`, `schema`, `config` ;
- `checksum` ;
- corriger le libellé perceptuel de `dedupe` ou livrer `img similar` ;
- `ai prompt` minimal avec cache et journal.

### Étape 1 — Documents

- `doc to-md` (noyau Rust + adaptateurs) ;
- `pdf extract`, `pdf to-img`, `img-to-pdf`, `pdf ocr` ;
- `pdf sanitize` / metadata ;
- `ai extract` avec preuves, contrôles, checkpoints ;
- `einvoice validate` puis `export`.

### Étape 2 — Recherche et données

- adaptateurs `search` + FTS5 + hybride ;
- `ask`/citations ;
- `data query`, `data diff`, `data validate` ;
- `code outline`, `code pack` ;
- `web linkcheck`, `web screenshot`.

### Étape 3 — Médias et workflows

- `meeting` / audio notes ;
- `srt` traduction ;
- `video trim`, `video thumbnail`, `video transcribe`, `video concat` ;
- `media fetch` ;
- `archive` complet ;
- `batch` avec checkpoint.

### Étape 4 — Agents, sécurité, conformité

- `mcp` local avec allowlist ;
- `secrets-scan`, `redact` réel, `age` ;
- `sbom`/licences, C2PA ;
- `share` temporaire ;
- `pdf sign`/PDF/A si la demande se confirme.

### Dépendances principales

- `doc to-md` et `pdf ocr` alimentent `ai extract` et `search`.
- `ai extract` a besoin de validateurs et du schéma JSON avant l'export e-invoice.
- `search` hybride a besoin des adaptateurs d'extraction de documents.
- `meeting` réutilise `audio transcribe`, `ai translate` et `srt`.
- `batch` doit être générique pour ne pas être réécrit dans chaque outil.
- `mcp` doit venir après une unification des arguments et de la sécurité des commandes.

---

## 8. Ce qu'il ne faut pas construire

- **Un wrapper de chat générique de plus.** mods, llm, aichat et d'autres occupent l'espace ; tbx doit miser sur les fichiers, les preuves, le local-first et la sécurité.
- **Un éditeur de texte, un navigateur, un lecteur multimédia ou un éditeur vidéo complet.**
- **Un moteur de sauvegarde/synchronisation.** Wrapper restic/rclone si besoin, ne pas réécrire.
- **Un gestionnaire de mots de passe ou un antivirus.**
- **Un remplaçant universel de grep.** Ajouter des adaptateurs de contenu à `search` ; ne pas refaire ripgrep.
- **Une plateforme RAG complète avec interface web.** Rester CLI, avec citations et base SQLite.
- **Une suite bureautique complète.** Conversion + extraction ciblée suffisent.
- **Une cryptographie maison.** Utiliser age/rage et les bibliothèques reconnues.
- **Un serveur MCP qui expose des commandes destructives par défaut.**
- **Un moteur d'inférence LLM.** Déléguer à Ollama/OpenAI-compatible.

---

## 9. Références

- [awesome-modern-cli](https://github.com/thegdsks/awesome-modern-cli)
- [awesome-cli-apps](https://github.com/agarrharr/awesome-cli-apps)
- [MarkItDown](https://github.com/microsoft/markitdown)
- [Docling](https://github.com/docling-project/docling)
- [mods](https://github.com/charmbracelet/mods)
- [llm](https://github.com/simonw/llm)
- [tinydoc](https://pypi.org/project/tinydoc/)
- [docket-idp](https://pypi.org/project/docket-idp/)
- [StringZilla CLI](https://github.com/ashvardanian/StringZilla-CLI)
- [qsv](https://github.com/jqnatividad/qsv)
- [rga](https://github.com/phiresky/ripgrep-all)
- [age](https://man.archlinux.org/man/age.1.en)
- [OCRmyPDF](https://ocrmypdf.readthedocs.io/)
- [pdfnative-cli (documentation)](https://pdfnative.dev/playgrounds/cli.html)
- [fbz](https://pypi.org/project/fbz/)
- [Docmax](https://pypi.org/project/Docmax/)
- [mediascribe](https://pypi.org/project/mediascribe/)
- [tardigrade](https://github.com/gnathoi/tardigrade)
- [max-cli](https://pypi.org/project/max-cli/)
- [yt-dlp](https://github.com/yt-dlp/yt-dlp)
- [Tesseract](https://github.com/tesseract-ocr/tesseract)
- [FFmpeg](https://ffmpeg.org/)
- [Pandoc](https://pandoc.org/)

---

## 10. Correspondance avec le PROJECT.md actuel

Le catalogue de PROJECT.md contient déjà beaucoup de ces idées. Les nouveautés principales de cette recherche sont :

- `doc to-md` et les adaptateurs de documents ;
- les sous-commandes PDF manquantes (extract, sanitize, rotate, reorder, watermark, sign, PDF/A) ;
- `img similar` et le déficit perceptuel de `dedupe` ;
- `doctor`, `ai check`, `schema`, `mcp`, `config` ;
- `ai prompt` / `ai chat` et la politique de preuves/revue ;
- `data query` / `diff` / `validate` ;
- `meeting`, `media fetch`, `video trim`, `video thumbnail`, `video transcribe` ;
- `checksum`, `batch`, `share`, `einvoice` ;
- `web screenshot`, `web linkcheck`.

Les idées déjà présentes dans PROJECT.md (organize, find, rm-safe, watch, parallel, pipeline, secrets-scan, redact, etc.) restent valables ; ce document ne les réécrit pas, il les complète.
