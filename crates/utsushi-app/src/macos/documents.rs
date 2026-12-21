//! Les fichiers que le système demande d'ouvrir : double clic dans le Finder, « Ouvrir avec », dépôt sur l'icône du Dock.
//! macOS les envoie à l'application déjà ouverte (CM17). Le message ne peut qu'ouvrir un fichier (CM18).
#![allow(unsafe_code)]

use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::NSApplicationWillFinishLaunchingNotification;
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventManager, NSNotification, NSNotificationCenter, NSObject, NSObjectProtocol,
};

const CORE_EVENTS: u32 = u32::from_be_bytes(*b"aevt");
const OPEN_DOCUMENTS: u32 = u32::from_be_bytes(*b"odoc");
const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

pub struct Ivars {
    open: Box<dyn Fn(PathBuf)>,
}

define_class!(
    // SAFETY : `NSObject` n'impose rien à ses sous-classes, et `Receiver` n'a pas de `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    pub struct Receiver;

    // SAFETY : signatures d'un observateur de notification et d'un gestionnaire d'Apple Events.
    impl Receiver {
        /// AppKit vient de poser ses propres gestionnaires, et n'a encore remis aucun fichier : le nôtre remplace le sien.
        #[unsafe(method(applicationWillFinishLaunching:))]
        fn will_finish_launching(&self, _notification: &NSNotification) {
            let manager = NSAppleEventManager::sharedAppleEventManager();
            // SAFETY : `openDocuments:withReply:` a la signature attendue ; classe et identifiant sont des codes de quatre
            // lettres, et `App` garde ce récepteur jusqu'à la fin.
            unsafe {
                let _: () = msg_send![
                    &manager,
                    setEventHandler: self,
                    andSelector: sel!(openDocuments:withReply:),
                    forEventClass: CORE_EVENTS,
                    andEventID: OPEN_DOCUMENTS,
                ];
            }
        }

        #[unsafe(method(openDocuments:withReply:))]
        fn open_documents(&self, event: &NSAppleEventDescriptor, _reply: &NSAppleEventDescriptor) {
            // Un seul fichier à la fois, comme sur la ligne de commande : le premier.
            if let Some(path) = paths_of(event).next() {
                (self.ivars().open)(path);
            }
        }
    }

    // SAFETY : `NSObjectProtocol` n'impose rien.
    unsafe impl NSObjectProtocol for Receiver {}
);

/// Les fichiers d'un message, dans leur ordre. Il peut venir de n'importe quel processus du compte : ce qui n'est pas l'URL
/// d'un fichier est ignoré.
fn paths_of(event: &NSAppleEventDescriptor) -> impl Iterator<Item = PathBuf> {
    // SAFETY : le mot-clé est un code de quatre lettres.
    let list: Option<Retained<NSAppleEventDescriptor>> =
        unsafe { msg_send![event, paramDescriptorForKeyword: DIRECT_OBJECT] };
    let count = list.as_ref().map_or(0, |list| list.numberOfItems());
    (1..=count).filter_map(move |index| list.as_ref()?.descriptorAtIndex(index)?.fileURLValue()?.to_file_path())
}

/// À appeler avant la boucle d'événements : un lancement par le Finder remet son fichier dès le démarrage.
pub fn listen(mtm: MainThreadMarker, open: impl Fn(PathBuf) + 'static) -> Retained<Receiver> {
    let receiver = Receiver::alloc(mtm).set_ivars(Ivars { open: Box::new(open) });
    // SAFETY : initialisation de `NSObject`.
    let receiver: Retained<Receiver> = unsafe { msg_send![super(receiver), init] };
    let observer: &AnyObject = &receiver;
    // SAFETY : la méthode a la signature d'un observateur ; un observateur libéré n'est plus appelé.
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            observer,
            sel!(applicationWillFinishLaunching:),
            Some(NSApplicationWillFinishLaunchingNotification),
            None,
        );
    }
    receiver
}
