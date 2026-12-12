// German catalog. Mirrors the keys in en.ts (the source of truth).
import type { Catalog } from "../index";

const de: Catalog = {
  // Folder upload + library delete.
  "library.or": "oder",
  "library.browseFolder": "einen Ordner",
  "library.dropzoneFolderLabel": "Ordner zum Hochladen auswählen",
  "library.uploadRescanning": "Hochgeladene Dateien werden indiziert...",
  "library.uploadRescanned": "Bibliothek aktualisiert (Index v{version}).",
  "library.uploadRescanFailed":
    "Hochgeladen, aber der Bibliotheksindex wurde nicht aktualisiert. Unter Verwalten neu einlesen.",
  "library.deleteAlbum": "Album löschen",
  "library.deleteTrack": "Titel löschen",
  "library.deleteAlbumConfirm":
    '"{title}" und die {count} Titel dauerhaft vom Server löschen? Dies kann nicht rückgängig gemacht werden.',
  "library.deleteTrackConfirm":
    '"{title}" dauerhaft vom Server löschen? Dies kann nicht rückgängig gemacht werden.',
  "library.deleteError": "Löschen fehlgeschlagen. Bitte erneut versuchen.",
  "brand.name": "Soul Audio",
  "app.name": "Soul Audio Server",

  "common.cancel": "Abbrechen",
  "common.confirm": "Bestätigen",
  "common.remove": "Entfernen",
  "common.working": "Wird ausgeführt...",
  "common.close": "Schließen",
  "common.done": "Fertig",
  "common.tryAgain": "Erneut versuchen.",

  "nav.sections": "Admin-Bereiche",
  "nav.dashboard": "Übersicht",
  "nav.users": "Benutzer",
  "nav.library": "Bibliothek",
  "nav.toggleSidebar": "Seitenleiste umschalten",

  "login.title": "Anmelden",
  "login.subtitle":
    "Geben Sie Ihre Admin-Zugangsdaten ein, um diesen Server zu verwalten.",
  "login.username": "Benutzername",
  "login.usernamePlaceholder": "admin",
  "login.password": "Passwort",
  "login.submit": "Anmelden",
  "login.submitting": "Anmeldung läuft...",
  "login.errorBadCredentials": "Falscher Benutzername oder falsches Passwort.",
  "login.errorThrottled":
    "Zu viele Versuche, bitte versuchen Sie es in Kürze erneut.",
  "login.errorUnreachable":
    "Server nicht erreichbar. Überprüfen Sie Ihre Verbindung.",
  "login.errorGeneric": "Anmeldung fehlgeschlagen. Erneut versuchen.",

  "account.menu": "Kontomenü",
  "account.signedIn": "Angemeldet",
  "account.administrator": "Administrator",
  "account.noAccess": "Kein Zugriff",
  "account.appearance": "Darstellung",
  "account.themeSystem": "System",
  "account.themeLight": "Hell",
  "account.themeDark": "Dunkel",
  "account.language": "Sprache",
  "account.changePassword": "Passwort ändern",
  "account.signOut": "Abmelden",

  "noAdmin.title": "Sie haben keinen Admin-Zugriff",
  "noAdmin.body":
    "Ihr Konto kann sich anmelden, aber es wurde ihm noch keine Verwaltungsberechtigung erteilt. Bitten Sie einen Administrator, Ihrem Konto die Bibliotheks- oder Benutzerverwaltung hinzuzufügen.",

  "dashboard.title": "Übersicht",
  "dashboard.subtitle": "Serverstatus und Bibliothekssteuerung.",
  "dashboard.loading": "Status wird geladen...",
  "dashboard.users": "Benutzer",
  "dashboard.libraryRoots": "Stammordner",
  "dashboard.uptime": "Betriebszeit",
  "dashboard.mediaRequests": "Medienanfragen",
  "dashboard.sectionUsage": "Nutzung",
  "dashboard.sectionOperations": "Betrieb",
  "dashboard.tracks": "Titel",
  "dashboard.albums": "Alben",
  "dashboard.artists": "Interpreten",
  "dashboard.genres": "Genres",
  "dashboard.libraryTime": "Spielzeit",
  "dashboard.serverVersion": "Serverversion",
  "dashboard.dataServed": "Ausgelieferte Daten",
  "dashboard.rescan": "Bibliothek neu einlesen",
  "dashboard.rescanning": "Wird neu eingelesen...",
  "dashboard.rescanHint":
    "Durchsucht die Bibliotheksordner erneut und baut den Index neu auf.",
  "dashboard.rescanned":
    "Neu eingelesen. Die Bibliothek ist jetzt bei Index v{version}.",
  "dashboard.errorLoad":
    "Serverstatus konnte nicht geladen werden. Erneut versuchen.",
  "dashboard.errorRescan":
    "Bibliothek konnte nicht neu eingelesen werden. Erneut versuchen.",
  "dashboard.na": "n/v",

  "users.title": "Benutzer",
  "users.subtitle":
    "Konten, die sich bei diesem Server anmelden können, und die Berechtigungen, die jedes besitzt.",
  "users.loading": "Benutzer werden geladen...",
  "users.empty": "Noch keine Benutzer.",
  "users.addUser": "Benutzer hinzufügen",
  "users.addTitle": "Benutzer hinzufügen",
  "users.editTitle": "Berechtigungen für {name} bearbeiten",
  "users.columnName": "Name",
  "users.columnId": "ID",
  "users.columnCapabilities": "Berechtigungen",
  "users.columnActions": "Aktionen",
  "users.adminBadge": "Admin",
  "users.editCaps": "Rechte bearbeiten",
  "users.resetPassword": "Passwort zurücksetzen",
  "users.resetPasswordTitle": "Passwort für {name} zurücksetzen",
  "users.resetNewPasswordLabel": "Neues Passwort für {name}",
  "users.resetSubmit": "Passwort zurücksetzen",
  "users.resetSubmitting": "Wird gespeichert...",
  "users.resetDone": "Das Passwort für {name} wurde zurückgesetzt.",
  "users.remove": "Entfernen",
  "users.removeTitle": "Benutzer entfernen",
  "users.removeConfirm":
    "{name} entfernen? Dies kann nicht rückgängig gemacht werden.",
  "users.selfEditCapsDisabled":
    "Sie können Ihre eigenen Berechtigungen nicht ändern.",
  "users.selfRemoveDisabled": "Sie können Ihr eigenes Konto nicht entfernen.",
  "users.errorLoad": "Benutzer konnten nicht geladen werden. Erneut versuchen.",
  "users.errorRemove": "Benutzer konnte nicht entfernt werden. Erneut versuchen.",
  "users.errorReset":
    "Passwort konnte nicht zurückgesetzt werden. Erneut versuchen.",

  "library.title": "Bibliothek",
  "library.subtitle":
    "Verwalten Sie, wo der Server nach Audio sucht, und bringen Sie den Index auf den neuesten Stand.",
  "library.rootsHeading": "Stammordner",
  "library.loading": "Stammordner werden geladen...",
  "library.noRoots":
    "Noch keine Stammordner. Fügen Sie unten einen hinzu, um mit der Indizierung zu beginnen.",
  "library.addRootLabel": "Stammordner hinzufügen",
  "library.addRootPlaceholder": "/mnt/music",
  "library.addRoot": "Stammordner hinzufügen",
  "library.adding": "Wird hinzugefügt...",
  "library.removeRootTitle": "Stammordner entfernen",
  "library.removeRootConfirm":
    "Stammordner {path} entfernen? Titel darunter verlassen die Bibliothek beim nächsten Neueinlesen.",
  "library.rescan": "Bibliothek neu einlesen",
  "library.rescanning": "Wird neu eingelesen...",
  "library.rescanHint":
    "Durchsucht jeden Stammordner erneut und bringt den Index auf den neuesten Stand.",
  "library.rescanned":
    "Neu eingelesen. Die Bibliothek ist jetzt bei Index v{version}.",
  "library.errorLoad":
    "Bibliotheks-Stammordner konnten nicht geladen werden. Erneut versuchen.",
  "library.errorAddRoot":
    "Stammordner konnte nicht hinzugefügt werden. Erneut versuchen.",
  "library.errorRemoveRoot":
    "Stammordner konnte nicht entfernt werden. Erneut versuchen.",
  "library.errorRescan":
    "Bibliothek konnte nicht neu eingelesen werden. Erneut versuchen.",
  "library.uploadHeading": "Hochladen",
  "library.uploadTo": "Hochladen nach",
  "library.dropzoneLabel": "Audiodateien zum Hochladen auswählen",
  "library.dropHere": "Audiodateien hierher ziehen, oder",
  "library.browse": "durchsuchen",
  "library.dropToUpload": "Zum Hochladen ablegen",
  "library.sizeHint": "Bis zu 2 GiB pro Datei.",
  "library.uploadOversized": "Über 2 GiB; der Server wird diese Datei ablehnen.",
  "library.uploadingAria": "{name} wird hochgeladen",
  "library.uploadedTo": "Hochgeladen nach",
  "library.uploadedIndex": " (Index v{version})",
  "library.uploadErrorAuth":
    "Ihre Sitzung ist abgelaufen. Melden Sie sich erneut an, um weiter hochzuladen.",
  "library.uploadErrorGeneric":
    "Diese Datei konnte nicht hochgeladen werden. Erneut versuchen.",

  "changePassword.title": "Passwort ändern",
  "changePassword.current": "Aktuelles Passwort",
  "changePassword.new": "Neues Passwort",
  "changePassword.confirm": "Neues Passwort bestätigen",
  "changePassword.submit": "Passwort ändern",
  "changePassword.submitting": "Wird gespeichert...",
  "changePassword.done": "Ihr Passwort wurde geändert.",
  "changePassword.errorEmpty": "Geben Sie ein neues Passwort ein.",
  "changePassword.errorMismatch": "Die neuen Passwörter stimmen nicht überein.",
  "changePassword.errorGeneric":
    "Das Passwort konnte nicht geändert werden. Bitte versuchen Sie es erneut.",

  "userForm.name": "Name",
  "userForm.namePlaceholder": "jdoe",
  "userForm.password": "Passwort",
  "userForm.capabilities": "Berechtigungen",
  "userForm.addSubmit": "Benutzer hinzufügen",
  "userForm.editSubmit": "Berechtigungen speichern",
  "userForm.submitting": "Wird gespeichert...",
  "userForm.errorGeneric":
    "Benutzer konnte nicht gespeichert werden. Erneut versuchen.",

  "caps.role": "Rolle",
  "caps.roleAdmin": "Admin",
  "caps.roleUploader": "Uploader",
  "caps.roleMember": "Mitglied",
  "caps.roleCustom": "Benutzerdefiniert",
  "caps.stream": "Bibliothek streamen und durchsuchen",
  "caps.upload": "Dateien in die Bibliothek hochladen",
  "caps.manage": "Bibliotheksordner und Neueinlesen verwalten",
  "caps.users": "Benutzerkonten verwalten",
  "caps.all": "Administrator (alle Berechtigungen)",
  "caps.allSupersedes":
    "Administrator ersetzt alle anderen Berechtigungen oben.",
  "library.browseTab": "Durchsuchen",
  "library.foldersTab": "Ordner",
  "library.manageTab": "Verwalten",
  "library.searchPlaceholder": "Titel, Alben, Interpreten suchen",
  "library.browseLoading": "Bibliothek wird geladen...",
  "library.browseError":
    "Bibliothek konnte nicht geladen werden. Erneut versuchen.",
  "library.noResults": "Keine Treffer.",
  "library.sectionAlbums": "Alben",
  "library.sectionTracks": "Titel",
  "library.sectionArtists": "Interpreten",
  "library.nTracks": "{count} Titel",
  "library.unknownTitle": "Ohne Titel",
  "library.unknownArtist": "Unbekannter Interpret",
  "library.unknownAlbum": "Unbekanntes Album",
  "library.detailArtist": "Interpret",
  "library.detailAlbum": "Album",
  "library.detailAlbumArtist": "Album-Interpret",
  "library.detailGenre": "Genre",
  "library.detailYear": "Jahr",
  "library.detailTrackNo": "Titelnr.",
  "library.detailDisc": "CD",
  "library.detailDuration": "Dauer",
  "library.detailFormat": "Format",
  "library.detailPath": "Pfad",
  "library.detailSize": "Größe",
  "library.foldersLoading": "Wird geladen...",
  "library.folderEmpty": "Leerer Ordner",
  "library.uploadingN": "{count} werden hochgeladen...",
  "library.uploadFailed": "Hochladen fehlgeschlagen. Erneut versuchen.",
  "library.dropHint":
    "Audiodateien auf einen Ordner ziehen, um sie dort hochzuladen.",
  "library.backToLibrary": "Zurück zur Bibliothek",
};

export default de;
