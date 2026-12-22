//! Sous-lot 2.7 : filtre d'exclusion de vie privée (C92 à C96, C102). Dossiers réels sous le dossier temporaire,
//! noms fictifs `ZZ-TEST-*`. Les cas qui demandent un droit ou une fonction du système (lien symbolique, nom court
//! 8.3, lettre de lecteur substituée) disent à voix haute quand ils sont ignorés : ils ne comptent alors pour rien.
#![cfg(any(windows, target_os = "macos"))]

mod commun;

use commun::{NOW, TempDir, contains_ci};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
#[cfg(windows)]
use std::{os::windows::process::CommandExt, process::Command, sync::Mutex};
use utsushi_store::exclusions::{self, ExclusionError, ExclusionFault};
use utsushi_store::{NotWritten, SaveOutcome, Store};

const MARKER: &str = "ZZ-TEST-prive";
static COUNTER: AtomicU32 = AtomicU32::new(0);
/// Une seule lettre de lecteur substituée à la fois dans tout le processus de test.
#[cfg(windows)]
static SUBST: Mutex<()> = Mutex::new(());

#[cfg(target_os = "macos")]
use std::os::unix::fs::{symlink as symlink_to_dir, symlink as symlink_to_file};
#[cfg(windows)]
use std::os::windows::fs::{symlink_dir as symlink_to_dir, symlink_file as symlink_to_file};

/// Un chemin absolu fictif : `C:\DEMO` ou `/DEMO`.
fn rooted(rest: &str) -> String {
    format!("{}{rest}", if cfg!(windows) { "C:\\" } else { "/" })
}

/// Arbre de dossiers de test : racine unique, supprimée à la fin (liens retirés avant, sans suivre leur cible).
struct Tree {
    root: PathBuf,
    links: Vec<PathBuf>,
}

impl Tree {
    fn new() -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("utsushi-excl-test-{}-{n}", std::process::id()));
        fs::create_dir_all(&root).expect("racine");
        // Forme canonique de la racine : le dossier temporaire peut passer par un nom court ou un lien.
        Self { root: fs::canonicalize(&root).map(|p| strip_verbatim(&p)).expect("canonique"), links: Vec::new() }
    }

    /// Crée le dossier `rel` (relatif à la racine) et le rend.
    fn dir(&self, rel: &str) -> PathBuf {
        let path = self.root.join(rel);
        fs::create_dir_all(&path).expect("dossier");
        path
    }

    /// Crée un fichier de synthèse `name` dans `dir` et le rend.
    fn file(&self, dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, b"x").expect("fichier");
        path
    }

    /// macOS n'a pas de jonction : un lien symbolique de dossier joue ce rôle.
    #[cfg(target_os = "macos")]
    fn junction(&mut self, link: &Path, target: &Path) {
        assert!(self.symlink_dir(link, target), "lien non créé");
    }

    /// Jonction `link` vers `target` (pas de droit particulier requis).
    #[cfg(windows)]
    fn junction(&mut self, link: &Path, target: &Path) {
        let status = Command::new("cmd").arg("/C").arg("mklink").arg("/J").arg(link).arg(target).output().expect("cmd");
        assert!(status.status.success(), "jonction non créée");
        self.links.push(link.to_owned());
    }

    /// Lien symbolique de dossier ; `false` si le système le refuse (droit ou mode développeur manquant).
    fn symlink_dir(&mut self, link: &Path, target: &Path) -> bool {
        if symlink_to_dir(target, link).is_ok() {
            self.links.push(link.to_owned());
            return true;
        }
        false
    }

    fn symlink_file(&mut self, link: &Path, target: &Path) -> bool {
        if symlink_to_file(target, link).is_ok() {
            self.links.push(link.to_owned());
            return true;
        }
        false
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        for link in self.links.iter().rev() {
            let _ = fs::remove_dir(link).or_else(|_| fs::remove_file(link));
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn strip_verbatim(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned())
}

/// Tout le dossier de données : nom de fichier vers contenu.
fn snapshot(dir: &TempDir) -> BTreeMap<String, Vec<u8>> {
    dir.names().into_iter().map(|name| (name.clone(), dir.read(&name))).collect()
}

fn open(dir: &TempDir) -> Store {
    Store::open(dir.path(), NOW)
}

/// Un magasin qui exclut `excluded`.
fn store_excluding(dir: &TempDir, excluded: &Path) -> Store {
    let mut store = open(dir);
    store.add_exclusion(excluded).expect("exclusion");
    store
}

fn assert_traceless(store: &mut Store, dir: &TempDir, file: &Path) {
    let before = snapshot(dir);
    assert!(store.is_excluded(file), "devrait être exclu : {}", MARKER);
    assert_eq!(store.note_opened(file, NOW), Ok(false), "pas de récent");
    assert_eq!(store.save_position(file, 120, NOW), Ok(false), "pas de reprise");
    assert_eq!(store.resume_position(file), None, "pas de reprise proposée");
    assert_eq!(store.clear_position(file), Ok(()));
    assert!(
        store.recents().iter().all(|r| !r.path.to_lowercase().contains(&MARKER.to_lowercase())),
        "aucun récent de ce dossier"
    );
    assert_eq!(snapshot(dir), before, "le dossier de données n'a pas bougé");
}

fn assert_recorded(store: &mut Store, file: &Path) {
    assert!(!store.is_excluded(file), "ne devrait pas être exclu : {}", MARKER);
    assert_eq!(store.note_opened(file, NOW), Ok(true));
    assert_eq!(store.save_position(file, 120, NOW), Ok(true));
    assert_eq!(store.resume_position(file), Some(120));
}

// ----- C92 : aucune trace pour un fichier d'un dossier exclu -----

#[test]
fn c92_un_fichier_d_un_dossier_exclu_ne_cree_ni_ne_modifie_aucun_fichier() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let file = tree.file(&excluded, "film.mp4");
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &excluded);
    assert_eq!(dir.names(), vec!["exclusions.dat".to_owned()], "seule la liste existe");
    assert_traceless(&mut store, &dir, &file);
}

#[test]
fn c92_l_exclusion_vaut_au_redemarrage_et_sans_ecrire_dans_le_dossier_de_donnees_existant() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let file = tree.file(&excluded, "film.mp4");
    let other = tree.file(&tree.dir("autre"), "film.mp4");
    let dir = TempDir::new();
    let mut store = open(&dir);
    store.note_opened(&other, NOW).expect("récent");
    store.save_position(&other, 90, NOW).expect("reprise");
    store.add_exclusion(&excluded).expect("exclusion");
    drop(store);
    let mut reopened = open(&dir);
    assert_traceless(&mut reopened, &dir, &file);
    assert_eq!(reopened.resume_position(&other), Some(90), "les autres fichiers gardent leur reprise");
}

/// macOS garde les `..` d'un chemin ; Windows les retire avant de comparer.
#[cfg(target_os = "macos")]
#[test]
fn c92_un_dossier_exclu_seulement_traverse_par_un_chemin_n_exclut_pas_le_fichier() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let outside = tree.file(&tree.dir("autre"), "film.mp4");
    let inside = tree.file(&excluded, "film.mp4");
    let dir = TempDir::new();
    let store = store_excluding(&dir, &excluded);
    assert!(!store.is_excluded(&excluded.join("../autre/film.mp4")), "{}", outside.display());
    assert!(store.is_excluded(&tree.root.join("autre/..").join(MARKER).join("film.mp4")), "{}", inside.display());
    assert!(store.is_excluded(&excluded.join("../autre/absent.mp4")), "introuvable : dans le doute, exclu");
}

#[test]
fn c92_un_dossier_voisin_et_un_fichier_du_dossier_parent_restent_enregistres() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let neighbour = tree.dir(&format!("{MARKER}2"));
    let sibling = tree.dir(&format!("{MARKER}-bis"));
    let in_parent = tree.file(&tree.root, "film.mp4");
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &excluded);
    for file in [tree.file(&neighbour, "a.mp4"), tree.file(&sibling, "b.mp4"), in_parent] {
        assert_recorded(&mut store, &file);
    }
}

#[test]
fn c92_le_nom_d_un_fichier_ne_fait_pas_d_un_fichier_un_dossier_exclu() {
    // Un fichier nommé comme le dossier exclu, à côté : son nom est un préfixe, pas un sous-dossier.
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let lookalike = tree.file(&tree.root, &format!("{MARKER}.mp4"));
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &excluded);
    assert_recorded(&mut store, &lookalike);
}

#[test]
fn c92_sans_liste_d_exclusion_rien_ne_change_meme_pour_un_chemin_qui_n_existe_pas() {
    let dir = TempDir::new();
    let mut store = open(&dir);
    let file = Path::new(commun::FILE_A);
    assert!(!store.is_excluded(file));
    assert_eq!(store.note_opened(file, NOW), Ok(true));
}

// ----- C93 : chemins refusés, liste intacte -----

#[test]
fn c93_un_chemin_invalide_est_refuse_et_la_liste_reste_valide() {
    let tree = Tree::new();
    let good = tree.dir(MARKER);
    let a_file = tree.file(&tree.root, "fichier.txt");
    let too_long = PathBuf::from(rooted(&"a".repeat(exclusions::MAX_PATH_CHARS)));
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &good);
    let before = snapshot(&dir);
    let cases: [(PathBuf, ExclusionError); 7] = [
        (PathBuf::from(r"DEMO\Prive"), ExclusionError::Relative),
        (PathBuf::from(r"\DEMO\Prive"), ExclusionError::Relative),
        (PathBuf::from("C:DEMO"), ExclusionError::Relative),
        (tree.root.join("ZZ-TEST-absent"), ExclusionError::NotAFolder),
        (a_file, ExclusionError::NotAFolder),
        (too_long, ExclusionError::TooLong),
        (tree.root.join("ZZ\nTEST"), ExclusionError::Invalid),
    ];
    for (path, expected) in cases {
        assert_eq!(store.add_exclusion(&path).unwrap_err(), expected, "{expected:?}");
    }
    assert_eq!(store.add_exclusion(Path::new("")).unwrap_err(), ExclusionError::Invalid);
    assert_eq!(store.exclusions().len(), 1, "la liste est restée valide");
    assert_eq!(snapshot(&dir), before, "rien n'a été écrit");
    assert_eq!(store.exclusions_fault(), None);
    assert!(store.add_exclusion(&tree.dir("autre")).is_ok(), "la liste accepte encore un dossier valide");
}

#[test]
fn c93_un_chemin_trop_long_est_refuse_avant_tout_acces_au_disque() {
    // Plus de 1 024 caractères : refusé même s'il existe (borne des récents, `recent.rs`).
    let dir = TempDir::new();
    let mut store = open(&dir);
    let long = PathBuf::from(rooted(&"é".repeat(1024)));
    assert_eq!(store.add_exclusion(&long).unwrap_err(), ExclusionError::TooLong);
    assert!(dir.names().is_empty());
}

#[test]
fn c93_la_liste_est_bornee_a_64_entrees() {
    let tree = Tree::new();
    let dir = TempDir::new();
    let mut store = open(&dir);
    for i in 0..exclusions::MAX_ENTRIES {
        store.add_exclusion(&tree.dir(&format!("d{i}"))).expect("entrée");
    }
    assert_eq!(store.add_exclusion(&tree.dir("de-trop")).unwrap_err(), ExclusionError::Full);
    assert_eq!(store.exclusions().len(), exclusions::MAX_ENTRIES);
    assert_eq!(Store::open(dir.path(), NOW).exclusions().len(), exclusions::MAX_ENTRIES, "le fichier reste lisible");
    assert!(dir.read("exclusions.dat").len() <= exclusions::MAX_FILE_BYTES);
}

#[test]
fn c93_un_dossier_ajouter_deux_fois_n_est_qu_une_entree() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let dir = TempDir::new();
    let mut store = open(&dir);
    store.add_exclusion(&excluded).expect("première");
    let upper = PathBuf::from(excluded.to_string_lossy().to_uppercase());
    store.add_exclusion(&upper).expect("même dossier, autre casse");
    store
        .add_exclusion(&PathBuf::from(format!("{}{}", excluded.display(), std::path::MAIN_SEPARATOR)))
        .expect("barre finale");
    assert_eq!(store.exclusions().len(), 1);
}

#[cfg(windows)]
#[test]
fn c93_l_entree_est_ecrite_sous_sa_forme_canonique_sans_prefixe_etendu() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let dir = TempDir::new();
    let mut store = open(&dir);
    store.add_exclusion(&PathBuf::from(format!(r"\\?\{}", excluded.display()))).expect("préfixe étendu");
    assert_eq!(store.exclusions(), [excluded.to_string_lossy().into_owned()]);
}

// ----- C94 : contournements -----

#[test]
fn c94_sous_dossiers_chemins_avec_points_points_casse_et_barres() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let deep = tree.dir(&format!("{MARKER}/saison 1/épisodes"));
    let file = tree.file(&deep, "ep1.mp4");
    tree.dir("ailleurs");
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &excluded);

    let forms = [
        file.clone(),
        PathBuf::from(file.to_string_lossy().to_uppercase()),
        PathBuf::from(file.to_string_lossy().to_lowercase()),
        PathBuf::from(file.to_string_lossy().replace('\\', "/")),
        #[cfg(windows)]
        PathBuf::from(format!(r"\\?\{}", file.display())),
        tree.root.join("ailleurs").join("..").join(MARKER).join("saison 1").join("épisodes").join("ep1.mp4"),
        excluded.join("saison 1").join("..").join("saison 1").join("épisodes").join("ep1.mp4"),
        excluded.join(".").join("saison 1").join("épisodes").join("ep1.mp4"),
        if cfg!(windows) {
            PathBuf::from(file.to_string_lossy().replace("\\saison 1\\", "\\\\saison 1\\\\"))
        } else {
            PathBuf::from(file.to_string_lossy().replace("/saison 1/", "//saison 1//"))
        },
    ];
    for form in forms {
        assert!(store.is_excluded(&form), "contournement non vu : {}", MARKER);
    }
    assert_traceless(&mut store, &dir, &file);
}

#[test]
fn c94_un_dossier_ajoute_avec_une_barre_finale_ou_une_autre_casse_exclut_pareil() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let file = tree.file(&excluded, "film.mp4");
    for spelled in [
        format!("{}{}", excluded.display(), std::path::MAIN_SEPARATOR),
        format!("{}/", excluded.display().to_string().replace('\\', "/")),
        excluded.to_string_lossy().to_uppercase(),
        #[cfg(windows)]
        format!(r"\\?\{}", excluded.display()),
        #[cfg(windows)]
        format!(r"\\?\{}\", excluded.display()),
    ] {
        let dir = TempDir::new();
        let mut store = open(&dir);
        store.add_exclusion(Path::new(&spelled)).expect("ajout");
        assert_traceless(&mut store, &dir, &file);
    }
}

#[test]
fn c94_une_jonction_vers_le_dossier_exclu_est_exclue() {
    let mut tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let file = tree.file(&excluded, "film.mp4");
    let link = tree.root.join("raccourci");
    tree.junction(&link, &excluded);
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &excluded);
    assert_traceless(&mut store, &dir, &link.join("film.mp4"));
    assert!(store.is_excluded(&file));
}

#[test]
fn c94_le_dossier_exclu_peut_etre_ajoute_par_sa_jonction() {
    let mut tree = Tree::new();
    let real = tree.dir(MARKER);
    let file = tree.file(&real, "film.mp4");
    let link = tree.root.join("raccourci");
    tree.junction(&link, &real);
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &link);
    assert_eq!(store.exclusions(), [real.to_string_lossy().into_owned()], "la cible réelle est enregistrée");
    assert_traceless(&mut store, &dir, &file);
    assert_traceless(&mut store, &dir, &link.join("film.mp4"));
}

#[test]
fn c94_une_jonction_dans_le_dossier_exclu_vers_l_exterieur_reste_exclue() {
    // Ce que l'utilisateur voit dans le dossier exclu est exclu, même si la cible est ailleurs.
    let mut tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let outside = tree.dir("dehors");
    tree.file(&outside, "film.mp4");
    let link = excluded.join("vers-dehors");
    tree.junction(&link, &outside);
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &excluded);
    assert_traceless(&mut store, &dir, &link.join("film.mp4"));
}

#[test]
fn c94_un_lien_symbolique_de_dossier_ou_de_fichier_est_suivi_dans_les_deux_sens() {
    let mut tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let real_file = tree.file(&excluded, "film.mp4");
    let outside = tree.dir("dehors");
    let outside_file = tree.file(&outside, "autre.mp4");
    let dir_link = tree.root.join("lien-dossier");
    if !tree.symlink_dir(&dir_link, &excluded) {
        eprintln!("IGNORÉ : lien symbolique impossible (droit manquant) : la jonction couvre le même cas");
        return;
    }
    let file_in = excluded.join("sortie.mp4");
    let file_out = outside.join("entree.mp4");
    assert!(tree.symlink_file(&file_in, &outside_file), "lien de fichier");
    assert!(tree.symlink_file(&file_out, &real_file), "lien de fichier");
    let tmp = TempDir::new();
    let mut store = store_excluding(&tmp, &excluded);
    assert_traceless(&mut store, &tmp, &dir_link.join("film.mp4"));
    assert_traceless(&mut store, &tmp, &file_in);
    assert_traceless(&mut store, &tmp, &file_out);
    assert_recorded(&mut store, &outside_file);
}

#[cfg(windows)]
#[test]
fn c94_un_nom_court_8_3_est_exclu() {
    let tree = Tree::new();
    let excluded = tree.dir("ZZ-TEST-Dossier-Prive-Long");
    let file = tree.file(&tree.dir("ZZ-TEST-Dossier-Prive-Long/Sous Dossier Long"), "Un Film Tres Long.mp4");
    let short = short_path(&file);
    if short.to_string_lossy().eq_ignore_ascii_case(&file.to_string_lossy()) {
        eprintln!("IGNORÉ : les noms courts 8.3 sont désactivés sur ce volume");
        return;
    }
    assert!(short.to_string_lossy().contains('~'), "forme courte attendue");
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &excluded);
    assert_traceless(&mut store, &dir, &short);
    // Et l'inverse : le dossier ajouté par son nom court est enregistré sous sa forme longue.
    let dir = TempDir::new();
    let mut store = open(&dir);
    store.add_exclusion(&short_path(&excluded)).expect("nom court");
    assert_eq!(store.exclusions(), [excluded.to_string_lossy().into_owned()]);
    assert_traceless(&mut store, &dir, &file);
}

#[cfg(windows)]
fn short_path(path: &Path) -> PathBuf {
    let output = Command::new("cmd")
        .raw_arg(format!("/C for %I in (\"{}\") do @echo %~sI", path.display()))
        .output()
        .expect("cmd");
    PathBuf::from(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Lettre de lecteur substituée à un dossier, retirée à la fin.
#[cfg(windows)]
struct Subst(String);

#[cfg(windows)]
impl Subst {
    fn new(target: &Path) -> Option<Self> {
        let letter = ('E'..='Z').rev().find(|l| !Path::new(&format!("{l}:\\")).exists())?;
        let drive = format!("{letter}:");
        let done = Command::new("subst").arg(&drive).arg(target).output().ok()?.status.success();
        done.then_some(Self(drive))
    }
}

#[cfg(windows)]
impl Drop for Subst {
    fn drop(&mut self) {
        let _ = Command::new("subst").arg(&self.0).arg("/D").output();
    }
}

#[cfg(windows)]
#[test]
fn c94_une_lettre_de_lecteur_substituee_est_exclue_dans_les_deux_sens() {
    let _guard = SUBST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let tree = Tree::new();
    let excluded = tree.dir("racine").join(MARKER);
    fs::create_dir_all(&excluded).expect("dossier");
    let file = tree.file(&excluded, "film.mp4");
    let Some(subst) = Subst::new(&tree.root.join("racine")) else {
        eprintln!("IGNORÉ : `subst` indisponible");
        return;
    };
    let via_drive = PathBuf::from(format!(r"{}\{MARKER}\film.mp4", subst.0));
    assert!(via_drive.exists(), "lecteur substitué en place");
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &excluded);
    assert_traceless(&mut store, &dir, &via_drive);

    let dir = TempDir::new();
    let mut store = open(&dir);
    store.add_exclusion(Path::new(&format!(r"{}\{MARKER}", subst.0))).expect("par la lettre substituée");
    assert_eq!(store.exclusions(), [excluded.to_string_lossy().into_owned()], "forme réelle enregistrée");
    assert_traceless(&mut store, &dir, &file);
}

#[cfg(windows)]
#[test]
fn c94_le_partage_administratif_local_d_un_dossier_est_exclu() {
    // `\\localhost\C$\...` et `\\127.0.0.1\C$\...` désignent le disque local : même fichier, autre écriture.
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let file = tree.file(&excluded, "film.mp4");
    let text = file.to_string_lossy().into_owned();
    let (drive, rest) = text.split_at(2);
    assert!(drive.ends_with(':'), "disque local attendu pour ce test");
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &excluded);
    let letter = &drive[..1];
    for host in ["localhost", "LOCALHOST", "127.0.0.1"] {
        let unc = PathBuf::from(format!(r"\\{host}\{letter}${rest}"));
        assert!(store.is_excluded(&unc), "partage administratif non vu ({host})");
        assert_eq!(store.note_opened(&unc, NOW), Ok(false));
    }
    let computer = std::env::var("COMPUTERNAME").expect("nom de l'ordinateur");
    assert!(store.is_excluded(Path::new(&format!(r"\\{computer}\{letter}${rest}"))));
    assert!(dir.names() == vec!["exclusions.dat".to_owned()]);
}

#[test]
fn c94_un_dossier_exclu_supprime_ensuite_reste_exclu_par_son_chemin() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let file = tree.file(&excluded, "film.mp4");
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &excluded);
    fs::remove_dir_all(&excluded).expect("suppression");
    assert!(store.is_excluded(&file), "le dossier n'existe plus, le chemin reste exclu");
    assert_eq!(store.note_opened(&file, NOW), Ok(false));
    assert!(store.is_excluded(&PathBuf::from(file.to_string_lossy().to_uppercase())));
}

#[test]
fn c94_un_chemin_relatif_est_resolu_comme_le_systeme_le_ferait() {
    // Le dossier de travail est celui du test : un chemin relatif vers le dossier exclu est exclu.
    let excluded = std::env::current_dir().expect("dossier courant").join(format!("target/{MARKER}-rel"));
    fs::create_dir_all(&excluded).expect("dossier");
    let file = excluded.join("film.mp4");
    fs::write(&file, b"x").expect("fichier");
    let dir = TempDir::new();
    let mut store = open(&dir);
    let added = store.add_exclusion(&excluded);
    let relative = Path::new("target").join(format!("{MARKER}-rel")).join("film.mp4");
    let excluded_relative = store.is_excluded(&relative);
    let _ = fs::remove_dir_all(&excluded);
    added.expect("exclusion");
    assert!(excluded_relative);
}

// ----- C95 : récents retirés tout de suite, reprise non purgeable dossier par dossier -----

#[test]
fn c95_ajouter_un_dossier_retire_ses_recents_tout_de_suite_et_du_fichier() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let inside = tree.file(&excluded, "a.mp4");
    let deeper = tree.file(&tree.dir(&format!("{MARKER}/sous")), "b.mp4");
    let outside = tree.file(&tree.dir("autre"), "c.mp4");
    let dir = TempDir::new();
    let mut store = open(&dir);
    for (i, path) in [&inside, &outside, &deeper].into_iter().enumerate() {
        store.note_opened(path, NOW + i as u64).expect("récent");
    }
    assert_eq!(store.recents().len(), 3);

    let added = store.add_exclusion(&excluded).expect("exclusion");
    assert_eq!(added.recents_removed, 2);
    assert_eq!(added.outcome, SaveOutcome::Written);
    let paths: Vec<_> = store.recents().iter().map(|e| e.path.clone()).collect();
    assert_eq!(paths, vec![outside.to_string_lossy().into_owned()]);
    assert!(!contains_ci(&dir.read("recent.dat"), MARKER), "plus de chemin exclu dans le fichier");
    assert!(
        !contains_ci(&dir.read("exclusions.dat"), "utsushi-store-test"),
        "la liste ne porte que les dossiers exclus"
    );
    assert_eq!(open(&dir).recents().len(), 1);
}

#[test]
fn c95_si_tous_les_recents_sont_retires_le_fichier_disparait() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let inside = tree.file(&excluded, "a.mp4");
    let dir = TempDir::new();
    let mut store = open(&dir);
    store.note_opened(&inside, NOW).expect("récent");
    assert_eq!(store.add_exclusion(&excluded).expect("exclusion").recents_removed, 1);
    assert!(!dir.exists("recent.dat"));
}

#[test]
fn c95_la_reprise_d_avant_l_exclusion_n_est_plus_proposee_et_s_efface_par_clear_resume() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let inside = tree.file(&excluded, "a.mp4");
    let dir = TempDir::new();
    let mut store = open(&dir);
    store.save_position(&inside, 300, NOW).expect("reprise");
    assert_eq!(store.resume_position(&inside), Some(300));
    store.add_exclusion(&excluded).expect("exclusion");
    assert_eq!(store.resume_position(&inside), None, "plus proposée");
    let before = dir.read("resume.dat");
    assert_eq!(store.clear_position(&inside), Ok(()));
    assert_eq!(dir.read("resume.dat"), before, "la reprise n'est pas purgée dossier par dossier");
    store.clear_resume().expect("effacer la reprise");
    assert!(!dir.exists("resume.dat") && !dir.exists("resume.key"));
    assert!(dir.exists("exclusions.dat"), "la liste d'exclusion reste");
}

#[test]
fn c95_en_mode_prive_les_recents_exclus_sont_retires_du_disque_mais_la_liste_n_est_pas_ecrite() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let inside = tree.file(&excluded, "a.mp4");
    let dir = TempDir::new();
    let mut store = open(&dir);
    store.note_opened(&inside, NOW).expect("récent");
    let private = utsushi_store::Preferences { private_mode: true, ..Default::default() };
    store.set_preferences(private).expect("mode privé");
    let added = store.add_exclusion(&excluded).expect("exclusion");
    assert_eq!(added.outcome, SaveOutcome::NotWritten(NotWritten::PrivateMode));
    assert_eq!(added.recents_removed, 1);
    assert!(!dir.exists("exclusions.dat"), "le mode privé n'écrit rien : la liste vaut pour la session");
    assert!(!dir.exists("recent.dat"), "effacer n'écrit pas : le chemin exclu n'est plus sur le disque");
    assert!(store.is_excluded(&inside), "exclu dès maintenant");
}

// ----- C96 : effacement -----

#[test]
fn c96_effacer_toutes_les_donnees_efface_aussi_la_liste_d_exclusion() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &excluded);
    store.note_opened(&tree.file(&tree.dir("autre"), "a.mp4"), NOW).expect("récent");
    dir.put("etranger.txt", b"pas a nous");
    dir.put("exclusions.dat.tmp", b"reste d'une ecriture");
    store.erase_everything().expect("tout effacer");
    assert_eq!(dir.names(), vec!["etranger.txt".to_owned()], "seul le fichier étranger reste");
}

#[test]
fn c96_effacer_toutes_les_donnees_vide_le_dossier_quand_il_ne_reste_que_la_liste() {
    let tree = Tree::new();
    let dir = TempDir::new();
    let store = store_excluding(&dir, &tree.dir(MARKER));
    store.erase_everything().expect("tout effacer");
    assert!(!dir.path().exists(), "le dossier de données est retiré");
}

#[test]
fn c96_effacer_l_historique_garde_la_liste_d_exclusion_qui_protege() {
    let tree = Tree::new();
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &tree.dir(MARKER));
    store.note_opened(&tree.file(&tree.dir("autre"), "a.mp4"), NOW).expect("récent");
    store.erase_playback_data().expect("historique");
    assert!(dir.exists("exclusions.dat"));
    assert_eq!(store.exclusions().len(), 1);
}

#[test]
fn c96_reinitialiser_les_reglages_ne_touche_pas_a_la_liste_d_exclusion() {
    let tree = Tree::new();
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &tree.dir(MARKER));
    store.reset_preferences(NOW).expect("réinitialisation");
    assert_eq!(store.exclusions().len(), 1);
    assert!(dir.exists("exclusions.dat"));
}

// ----- Retrait d'une entrée -----

#[test]
fn retirer_un_dossier_le_remet_dans_l_enregistrement_et_vide_le_fichier_a_la_fin() {
    let tree = Tree::new();
    let (a, b) = (tree.dir("a"), tree.dir("b"));
    let (fa, fb) = (tree.file(&a, "x.mp4"), tree.file(&b, "y.mp4"));
    let dir = TempDir::new();
    let mut store = open(&dir);
    store.add_exclusion(&a).expect("a");
    store.add_exclusion(&b).expect("b");
    assert_eq!(store.remove_exclusion(0), Ok(SaveOutcome::Written));
    assert_eq!(store.exclusions().len(), 1);
    assert_eq!(open(&dir).exclusions().len(), 1, "retrait écrit");
    assert_eq!(store.remove_exclusion(5), Err(ExclusionError::NoSuchEntry));
    let removed_is_a = !store.is_excluded(&fa) ^ !store.is_excluded(&fb);
    assert!(removed_is_a, "exactement un des deux dossiers reste exclu");
    assert_eq!(store.remove_exclusion(0), Ok(SaveOutcome::Written));
    assert!(!dir.exists("exclusions.dat"), "plus d'entrée : plus de fichier");
    assert_recorded(&mut store, &fa);
}

// ----- C102 : fichier d'exclusion illisible -----

fn faulty_cases() -> Vec<(&'static str, Vec<u8>, ExclusionFault)> {
    let big = format!("utsushi-exclusions 1\n{}", format!("{}\n", rooted("a")).repeat(exclusions::MAX_FILE_BYTES / 3))
        .into_bytes();
    let many_lines: String = (0..=exclusions::MAX_ENTRIES).map(|i| format!("{}\n", rooted(&format!("a{i}")))).collect();
    let many = format!("utsushi-exclusions 1\n{many_lines}").into_bytes();
    vec![
        ("trop gros", big, ExclusionFault::TooLarge),
        ("trop d'entrées", many, ExclusionFault::TooManyEntries),
        ("sans en-tête", format!("{}\n", rooted("a")).into_bytes(), ExclusionFault::Malformed),
        ("vide", Vec::new(), ExclusionFault::Malformed),
        (
            "version inconnue",
            format!("utsushi-exclusions 2\n{}\n", rooted("a")).into_bytes(),
            ExclusionFault::UnknownVersion,
        ),
        ("pas du texte", vec![0xff, 0xfe, 0x00, 0x80], ExclusionFault::NotText),
        ("entrée relative", b"utsushi-exclusions 1\nDEMO\\Prive\n".to_vec(), ExclusionFault::Malformed),
        (
            "ligne vide",
            format!("utsushi-exclusions 1\n{0}\n\n{0}b\n", rooted("a")).into_bytes(),
            ExclusionFault::Malformed,
        ),
        (
            "caractère de contrôle",
            format!("utsushi-exclusions 1\n{}\x07\n", rooted("a")).into_bytes(),
            ExclusionFault::Malformed,
        ),
        (
            "chemin trop long",
            format!("utsushi-exclusions 1\n{}\n", rooted(&"a".repeat(2000))).into_bytes(),
            ExclusionFault::Malformed,
        ),
    ]
}

#[test]
fn c102_un_fichier_d_exclusion_refuse_arrete_tout_enregistrement_et_n_est_jamais_ecrase() {
    let tree = Tree::new();
    let file = tree.file(&tree.dir("autre"), "a.mp4");
    let folder = tree.dir(MARKER);
    for (what, bytes, fault) in faulty_cases() {
        let dir = TempDir::new();
        dir.put("exclusions.dat", &bytes);
        let mut store = open(&dir);
        assert_eq!(store.exclusions_fault(), Some(fault), "{what}");
        assert!(store.exclusions().is_empty(), "{what}");

        assert_eq!(store.note_opened(&file, NOW), Ok(false), "{what} : pas de récent");
        assert_eq!(store.save_position(&file, 100, NOW), Ok(false), "{what} : pas de reprise");
        assert_eq!(store.resume_position(&file), None, "{what}");
        assert!(store.recents().is_empty(), "{what}");
        assert_eq!(store.add_exclusion(&folder).unwrap_err(), ExclusionError::FaultyFile, "{what}");
        assert_eq!(store.remove_exclusion(0).unwrap_err(), ExclusionError::FaultyFile, "{what}");
        assert_eq!(
            store.set_preferences(utsushi_store::Preferences::default()).map(|_| ()),
            Ok(()),
            "les réglages restent modifiables"
        );
        drop(store);
        assert_eq!(dir.read("exclusions.dat"), bytes, "{what} : jamais écrasé");
        assert!(
            dir.names().iter().all(|n| n == "exclusions.dat" || n == "preferences.toml"),
            "{what} : aucun fichier de trace créé : {:?}",
            dir.names()
        );
    }
}

#[test]
fn c102_un_fichier_d_exclusion_illisible_n_est_pas_non_plus_efface_par_un_demarrage_ou_un_historique_efface() {
    let dir = TempDir::new();
    dir.put("exclusions.dat", b"corrompu");
    let mut store = open(&dir);
    store.erase_playback_data().expect("historique");
    store.reset_preferences(NOW).expect("réinitialisation");
    drop(store);
    assert_eq!(dir.read("exclusions.dat"), b"corrompu");
    assert!(open(&dir).exclusions_fault().is_some());
}

#[test]
fn c102_un_fichier_qui_est_un_dossier_est_illisible_et_garde() {
    let dir = TempDir::new();
    fs::create_dir_all(dir.file("exclusions.dat")).expect("dossier à la place du fichier");
    let mut store = open(&dir);
    assert_eq!(store.exclusions_fault(), Some(ExclusionFault::Unreadable));
    assert_eq!(store.note_opened(Path::new(commun::FILE_A), NOW), Ok(false));
    assert!(dir.file("exclusions.dat").is_dir());
}

#[test]
fn c102_reparer_le_fichier_puis_reessayer_reprend_l_enregistrement_et_la_liste() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let secret = tree.file(&excluded, "film.mp4");
    let normal = tree.file(&tree.dir("autre"), "a.mp4");
    let dir = TempDir::new();
    dir.put("exclusions.dat", b"corrompu");
    let mut store = open(&dir);
    assert_eq!(store.note_opened(&normal, NOW), Ok(false));
    dir.put("exclusions.dat", format!("utsushi-exclusions 1\n{}\n", excluded.display()).as_bytes());
    store.reload_exclusions();
    assert_eq!(store.exclusions_fault(), None);
    assert_eq!(store.exclusions().len(), 1);
    assert_eq!(store.note_opened(&normal, NOW), Ok(true), "l'enregistrement reprend");
    assert_eq!(store.note_opened(&secret, NOW), Ok(false), "et la liste vaut");
    // Réessayer sur un fichier encore illisible ne change rien et ne l'écrase pas.
    dir.put("exclusions.dat", b"encore corrompu");
    store.reload_exclusions();
    assert!(store.exclusions_fault().is_some());
    assert_eq!(dir.read("exclusions.dat"), b"encore corrompu");
    assert_eq!(store.note_opened(&normal, NOW), Ok(false));
}

#[test]
fn c102_un_fichier_valide_de_la_borne_est_accepte() {
    let tree = Tree::new();
    let dir = TempDir::new();
    let lines: String =
        (0..exclusions::MAX_ENTRIES).map(|i| format!("{}\n", tree.root.join(format!("d{i}")).display())).collect();
    dir.put("exclusions.dat", format!("utsushi-exclusions 1\n{lines}").as_bytes());
    let store = open(&dir);
    assert_eq!(store.exclusions_fault(), None);
    assert_eq!(store.exclusions().len(), exclusions::MAX_ENTRIES);
}

// ----- C29 : aucun chemin hors des deux fichiers qui en portent -----

#[test]
fn c29_aucun_chemin_dans_le_journal_les_erreurs_ni_le_debug() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let file = tree.file(&excluded, "film.mp4");
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &excluded);
    store.note_opened(&file, NOW).expect("exclu");
    store.save_position(&file, 100, NOW).expect("exclu");
    let errors = [
        store.add_exclusion(&tree.root.join("ZZ-TEST-absent")).unwrap_err(),
        store.add_exclusion(Path::new("ZZ-TEST-relatif")).unwrap_err(),
    ];
    for error in errors {
        let text = format!("{error} {error:?}");
        assert!(!contains_ci(text.as_bytes(), "ZZ-TEST") && !contains_ci(text.as_bytes(), "utsushi-excl"), "{text}");
    }
    let debug = format!("{store:?}");
    assert!(!contains_ci(debug.as_bytes(), MARKER) && !contains_ci(debug.as_bytes(), "utsushi-excl"), "{debug}");
    for name in dir.names() {
        if name != "exclusions.dat" {
            assert!(!contains_ci(&dir.read(&name), MARKER), "{name} contient un chemin exclu");
        }
    }
}

// ----- Second avis (Sol) : refus par défaut, purge rejouable -----

#[test]
fn c94_un_chemin_que_le_systeme_ne_resout_pas_est_exclu_par_defaut() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let other = tree.dir("autre");
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &excluded);
    let before = snapshot(&dir);
    // Fichier absent, dossier parent absent : la résolution échoue, le chemin textuel diffère du dossier exclu.
    for ghost in [other.join("fantome.mp4"), other.join("fantome").join("film.mp4")] {
        assert!(store.is_excluded(&ghost), "résolution impossible : exclu par défaut");
        assert_eq!(store.note_opened(&ghost, NOW), Ok(false));
        assert_eq!(store.save_position(&ghost, 120, NOW), Ok(false));
        assert_eq!(store.resume_position(&ghost), None);
    }
    assert_eq!(snapshot(&dir), before, "rien n'a été écrit");
    // Un fichier réel hors du dossier exclu reste enregistré.
    let real = tree.file(&other, "reel.mp4");
    assert_recorded(&mut store, &real);
}

#[test]
fn c94_sans_exclusion_un_chemin_inexistant_n_est_pas_exclu() {
    let dir = TempDir::new();
    let store = open(&dir);
    assert!(!store.is_excluded(Path::new(&rooted("ZZ-TEST-introuvable/film.mp4"))));
}

#[test]
fn c95_une_purge_des_recents_qui_echoue_se_rejoue_sans_ecrire_la_liste_avant() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let inside = tree.file(&excluded, "a.mp4");
    let outside = tree.file(&tree.dir("autre"), "c.mp4");
    let dir = TempDir::new();
    let mut store = open(&dir);
    store.note_opened(&inside, NOW).expect("récent");
    store.note_opened(&outside, NOW + 1).expect("récent");
    let recents = dir.file("recent.dat");
    let saved = dir.read("recent.dat");
    // Un dossier à la place du fichier : le remplacement atomique échoue.
    fs::remove_file(&recents).expect("retrait");
    fs::create_dir(&recents).expect("dossier");

    assert!(store.add_exclusion(&excluded).is_err(), "la purge échoue : l'ajout échoue");
    assert!(store.exclusions().is_empty(), "la liste en mémoire est rétablie");
    assert!(!dir.exists("exclusions.dat"), "la liste n'est pas écrite avant la purge");
    assert_eq!(store.recents().len(), 2, "les récents sont toujours en mémoire : le nouvel essai les purge");

    fs::remove_dir(&recents).expect("retrait du dossier");
    fs::write(&recents, &saved).expect("remise");
    let added = store.add_exclusion(&excluded).expect("le second essai aboutit");
    assert_eq!(added.recents_removed, 1);
    assert!(!contains_ci(&dir.read("recent.dat"), MARKER), "le fichier est purgé");
    let reopened = open(&dir);
    assert_eq!(reopened.exclusions().len(), 1);
    assert_eq!(reopened.recents().len(), 1, "rien ne revient après un redémarrage");
}

#[test]
fn c95_si_l_ecriture_de_la_liste_echoue_les_recents_purges_ne_reviennent_pas() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let inside = tree.file(&excluded, "a.mp4");
    let dir = TempDir::new();
    let mut store = open(&dir);
    store.note_opened(&inside, NOW).expect("récent");
    fs::create_dir(dir.file("exclusions.dat")).expect("dossier à la place de la liste");
    assert!(store.add_exclusion(&excluded).is_err());
    assert!(store.exclusions().is_empty(), "la liste n'a pas été adoptée");
    assert!(!dir.exists("recent.dat"), "les récents du dossier restent retirés du disque");
}

// ----- CM22 : les chemins de macOS (docs/LOT-MACOS.md) -----

#[cfg(target_os = "macos")]
#[test]
fn cm22_les_accents_ecrits_de_deux_facons_ne_contournent_pas_l_exclusion() {
    let tree = Tree::new();
    let excluded = tree.dir("ZZ-TEST-prive-e\u{301}te\u{301}");
    let file = tree.file(&excluded, "film.mp4");
    let composed = tree.root.join("zz-test-PRIVE-\u{e9}t\u{c9}").join("film.mp4");
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &excluded);
    assert_traceless(&mut store, &dir, &file);
    assert_traceless(&mut store, &dir, &composed);
    // Même une fois le dossier supprimé, quand seule l'écriture du chemin peut le dire.
    fs::remove_dir_all(&excluded).expect("suppression");
    assert!(store.is_excluded(&composed));
}

#[cfg(target_os = "macos")]
#[test]
fn cm22_les_autres_chemins_du_meme_dossier_sont_exclus() {
    let tree = Tree::new();
    let excluded = tree.dir(MARKER);
    let file = tree.file(&excluded, "film.mp4");
    let real = file.to_string_lossy().into_owned();
    assert!(real.starts_with("/private/var/"), "dossier temporaire attendu sous /private/var");
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, &excluded);
    for other in [real.replacen("/private/var/", "/var/", 1), format!("/System/Volumes/Data{real}")] {
        let other = Path::new(&other);
        assert!(other.exists(), "autre chemin du même fichier");
        assert_traceless(&mut store, &dir, other);
    }
    // Et l'inverse : le dossier ajouté par son autre chemin.
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, Path::new(&format!("/System/Volumes/Data{}", excluded.display())));
    assert_traceless(&mut store, &dir, &file);
}

#[cfg(target_os = "macos")]
#[test]
fn cm22_exclure_la_racine_du_disque_exclut_tout() {
    let tree = Tree::new();
    let file = tree.file(&tree.dir("autre"), "film.mp4");
    let dir = TempDir::new();
    let mut store = store_excluding(&dir, Path::new("/"));
    assert_traceless(&mut store, &dir, &file);
}
