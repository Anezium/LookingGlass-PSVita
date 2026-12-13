use crate::assets::PackLanguage;
use crate::preferences::LanguageChoice;

pub(super) struct Messages {
    pub prompt: &'static str,
    pub getting: &'static str,
    pub writing: &'static str,
    pub failed: &'static str,
    pub storage: &'static str,
    pub restored: &'static str,
    pub recovery: &'static str,
    pub relaunch: &'static str,
}

const EN: Messages = Messages {
    prompt: "Download, install and restart Alice?",
    getting: "Downloading and checking the update…",
    writing: "Installing. Keep the game open.",
    failed: "Update failed. You can keep playing.",
    storage: "Cannot install. Check permissions and leave 100 MiB free on ux0:.",
    restored: "The previous version was restored. Open Alice again.",
    recovery:
        "Keep ux0:data/ALICELG01-update. Reinstall the official VPK with VitaShell before playing.",
    relaunch: "Update installed. Open Alice again from LiveArea.",
};
const FR: Messages = Messages {
    prompt: "Télécharger la mise à jour, l’installer et relancer Alice ?",
    getting: "Téléchargement et vérification de la mise à jour…",
    writing: "Installation en cours. Garde le jeu ouvert.",
    failed: "Échec de la mise à jour. Tu peux continuer à jouer.",
    storage: "Installation impossible. Vérifie les permissions et libère 100 Mio sur ux0:.",
    restored: "La version précédente a été restaurée. Relance Alice.",
    recovery:
        "Garde ux0:data/ALICELG01-update. Réinstalle le VPK officiel avec VitaShell avant de jouer.",
    relaunch: "Mise à jour installée. Relance Alice depuis le LiveArea.",
};
const DE: Messages = Messages {
    prompt: "Update herunterladen, installieren und Alice neu starten?",
    getting: "Update wird heruntergeladen und geprüft…",
    writing: "Installation läuft. Lass das Spiel geöffnet.",
    failed: "Update fehlgeschlagen. Du kannst weiterspielen.",
    storage: "Installation fehlgeschlagen. Prüfe die Berechtigungen und halte 100 MiB auf ux0: frei.",
    restored: "Die vorherige Version wurde wiederhergestellt. Starte Alice erneut.",
    recovery:
        "Behalte ux0:data/ALICELG01-update. Installiere vor dem Spielen das offizielle VPK erneut mit VitaShell.",
    relaunch: "Update installiert. Starte Alice erneut im LiveArea.",
};
const ES: Messages = Messages {
    prompt: "¿Descargar la actualización, instalarla y reiniciar Alice?",
    getting: "Descargando y verificando la actualización…",
    writing: "Instalando. Mantén el juego abierto.",
    failed: "No se pudo actualizar. Puedes seguir jugando.",
    storage: "No se pudo instalar. Comprueba los permisos y deja 100 MiB libres en ux0:.",
    restored: "Se ha restaurado la versión anterior. Vuelve a abrir Alice.",
    recovery:
        "Conserva ux0:data/ALICELG01-update. Reinstala el VPK oficial con VitaShell antes de jugar.",
    relaunch: "Actualización instalada. Abre Alice de nuevo desde LiveArea.",
};
pub(super) fn for_language(choice: &LanguageChoice) -> &'static Messages {
    match choice {
        LanguageChoice::French => &FR,
        LanguageChoice::German => &DE,
        LanguageChoice::Spanish => &ES,
        LanguageChoice::Auto => match crate::preferences::system_language() {
            Some(PackLanguage::French) => &FR,
            Some(PackLanguage::German) => &DE,
            Some(PackLanguage::Spanish) => &ES,
            _ => &EN,
        },
        _ => &EN,
    }
}
