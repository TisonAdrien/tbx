# Contribuer à tbx

Merci de vouloir contribuer !

## Setup

    git clone https://github.com/TisonAdrien/tbx
    cd tbx
    cargo test --workspace
    cargo run -- --help

## Ajouter un outil

1. Créer un module dans crates/tbx-tools/src/NOM.rs

2. Définir ses arguments avec clap::Args :

    #[derive(clap::Args, Debug, Clone)]
    pub struct MonOutilArgs {
        /// Description affichée dans --help
        pub paths: Vec<std::path::PathBuf>,
    }

3. Implémenter le trait Tool :

    pub struct MonOutil { pub args: MonOutilArgs }

    impl tbx_core::Tool for MonOutil {
        fn name(&self) -> &'static str { "mon-outil" }
        fn description(&self) -> &'static str { "Une ligne de description" }
        fn run(&self, ctx: &tbx_core::Context) -> anyhow::Result<()> {
            // Utiliser ctx.dry().execute(...) pour les actions destructives
            Ok(())
        }
    }

4. Enregistrer dans crates/tbx-tools/src/lib.rs (pub mod) et dans
   crates/tbx-cli/src/main.rs (variante Cmd + match).

5. Ajouter un test dans le même fichier (#[cfg(test)] mod tests).

## Contrat commun (obligatoire)

- --dry-run DOIT être respecté pour toute action destructive
- Supporte --json si l'outil produit une sortie structurée
- Utilise Context::say / Context::detail (pas println! direct)
- Barre de progression via tbx_core::progress_bar quand pertinent
- Messages d'erreur explicites via anyhow::Context

## Pull request

- Un outil = une PR (facilite la review)
- cargo fmt --all et cargo clippy --workspace -- -D warnings doivent passer
- Décris l'usage dans le README si tu ajoutes un outil phare
