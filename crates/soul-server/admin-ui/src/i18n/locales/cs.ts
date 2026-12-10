// Czech catalog. Mirrors the keys in en.ts (the source of truth).
import type { Catalog } from "../index";

const cs: Catalog = {
  "brand.name": "Soul Audio",
  "app.name": "Soul Server",

  "common.cancel": "Zrušit",
  "common.confirm": "Potvrdit",
  "common.remove": "Odebrat",
  "common.working": "Provádí se...",
  "common.close": "Zavřít",
  "common.done": "Hotovo",
  "common.tryAgain": "Zkuste to znovu.",

  "nav.sections": "Sekce správy",
  "nav.dashboard": "Přehled",
  "nav.users": "Uživatelé",
  "nav.library": "Knihovna",
  "nav.toggleSidebar": "Přepnout postranní panel",

  "login.title": "Přihlásit se",
  "login.subtitle":
    "Zadejte přihlašovací údaje správce pro správu tohoto serveru.",
  "login.username": "Uživatelské jméno",
  "login.usernamePlaceholder": "admin",
  "login.password": "Heslo",
  "login.submit": "Přihlásit se",
  "login.submitting": "Přihlašování...",
  "login.errorBadCredentials": "Nesprávné uživatelské jméno nebo heslo.",
  "login.errorThrottled": "Příliš mnoho pokusů, zkuste to brzy znovu.",
  "login.errorUnreachable":
    "Nepodařilo se spojit se serverem. Zkontrolujte připojení.",
  "login.errorGeneric": "Přihlášení se nezdařilo. Zkuste to znovu.",

  "account.menu": "Nabídka účtu",
  "account.signedIn": "Přihlášeno",
  "account.administrator": "Správce",
  "account.noAccess": "Žádný přístup",
  "account.appearance": "Vzhled",
  "account.themeSystem": "Systém",
  "account.themeLight": "Světlý",
  "account.themeDark": "Tmavý",
  "account.language": "Jazyk",
  "account.changePassword": "Změnit heslo",
  "account.signOut": "Odhlásit se",

  "noAdmin.title": "Nemáte přístup správce",
  "noAdmin.body":
    "Váš účet se může přihlásit, ale zatím mu nebylo uděleno žádné oprávnění ke správě. Požádejte správce, aby vašemu účtu přidal správu knihovny nebo uživatelů.",

  "dashboard.title": "Přehled",
  "dashboard.subtitle": "Stav serveru a ovládání knihovny.",
  "dashboard.loading": "Načítání stavu...",
  "dashboard.users": "Uživatelé",
  "dashboard.libraryRoots": "Kořenové složky",
  "dashboard.uptime": "Doba provozu",
  "dashboard.v0Requests": "Požadavky /v0",
  "dashboard.dataServed": "Odeslaná data",
  "dashboard.rescan": "Znovu prohledat knihovnu",
  "dashboard.rescanning": "Prohledávání...",
  "dashboard.rescanHint":
    "Znovu projde kořenové složky knihovny a sestaví index.",
  "dashboard.rescanned": "Prohledáno. Knihovna je nyní na indexu v{version}.",
  "dashboard.errorLoad": "Nepodařilo se načíst stav serveru. Zkuste to znovu.",
  "dashboard.errorRescan":
    "Nepodařilo se znovu prohledat knihovnu. Zkuste to znovu.",
  "dashboard.na": "n/a",

  "users.title": "Uživatelé",
  "users.subtitle":
    "Účty, které se mohou přihlásit k tomuto serveru, a oprávnění, která každý z nich má.",
  "users.loading": "Načítání uživatelů...",
  "users.empty": "Zatím žádní uživatelé.",
  "users.addUser": "Přidat uživatele",
  "users.addTitle": "Přidat uživatele",
  "users.editTitle": "Upravit oprávnění uživatele {name}",
  "users.columnName": "Jméno",
  "users.columnId": "ID",
  "users.columnCapabilities": "Oprávnění",
  "users.columnActions": "Akce",
  "users.adminBadge": "Správce",
  "users.editCaps": "Upravit oprávnění",
  "users.resetPassword": "Obnovit heslo",
  "users.resetPasswordTitle": "Obnovit heslo uživatele {name}",
  "users.resetNewPasswordLabel": "Nové heslo pro {name}",
  "users.resetSubmit": "Obnovit heslo",
  "users.resetSubmitting": "Ukládání...",
  "users.resetDone": "Heslo uživatele {name} bylo obnoveno.",
  "users.remove": "Odebrat",
  "users.removeTitle": "Odebrat uživatele",
  "users.removeConfirm":
    "Odebrat uživatele {name}? Tuto akci nelze vrátit zpět.",
  "users.selfEditCapsDisabled": "Nemůžete měnit vlastní oprávnění.",
  "users.selfRemoveDisabled": "Nemůžete odebrat vlastní účet.",
  "users.errorLoad": "Nepodařilo se načíst uživatele. Zkuste to znovu.",
  "users.errorRemove": "Nepodařilo se odebrat uživatele. Zkuste to znovu.",
  "users.errorReset": "Nepodařilo se obnovit heslo. Zkuste to znovu.",

  "library.title": "Knihovna",
  "library.subtitle":
    "Spravujte, kde server hledá zvuk, a udržujte index aktuální.",
  "library.rootsHeading": "Kořenové složky",
  "library.loading": "Načítání kořenových složek...",
  "library.noRoots":
    "Zatím žádné kořenové složky. Přidejte níže jednu a začněte indexovat.",
  "library.addRootLabel": "Přidat kořenovou složku",
  "library.addRootPlaceholder": "/mnt/music",
  "library.addRoot": "Přidat složku",
  "library.adding": "Přidávání...",
  "library.removeRootTitle": "Odebrat kořenovou složku",
  "library.removeRootConfirm":
    "Odebrat kořenovou složku {path}? Skladby v ní opustí knihovnu při příštím prohledání.",
  "library.rescan": "Znovu prohledat knihovnu",
  "library.rescanning": "Prohledávání...",
  "library.rescanHint":
    "Znovu projde každou kořenovou složku a udržuje index aktuální.",
  "library.rescanned": "Prohledáno. Knihovna je nyní na indexu v{version}.",
  "library.errorLoad":
    "Nepodařilo se načíst kořenové složky knihovny. Zkuste to znovu.",
  "library.errorAddRoot":
    "Nepodařilo se přidat kořenovou složku. Zkuste to znovu.",
  "library.errorRemoveRoot":
    "Nepodařilo se odebrat kořenovou složku. Zkuste to znovu.",
  "library.errorRescan":
    "Nepodařilo se znovu prohledat knihovnu. Zkuste to znovu.",
  "library.uploadHeading": "Nahrát",
  "library.uploadTo": "Nahrát do",
  "library.dropzoneLabel": "Vybrat zvukové soubory k nahrání",
  "library.dropHere": "Přetáhněte sem zvukové soubory nebo",
  "library.browse": "procházet",
  "library.dropToUpload": "Pusťte pro nahrání",
  "library.sizeHint": "Až 2 GiB na soubor.",
  "library.uploadOversized": "Přes 2 GiB; server tento soubor odmítne.",
  "library.uploadingAria": "Nahrávání {name}",
  "library.uploadedTo": "Nahráno do",
  "library.uploadedIndex": " (index v{version})",
  "library.uploadErrorAuth":
    "Vaše relace vypršela. Pro pokračování v nahrávání se znovu přihlaste.",
  "library.uploadErrorGeneric":
    "Tento soubor se nepodařilo nahrát. Zkuste to znovu.",

  "changePassword.title": "Změnit heslo",
  "changePassword.current": "Současné heslo",
  "changePassword.new": "Nové heslo",
  "changePassword.confirm": "Potvrďte nové heslo",
  "changePassword.submit": "Změnit heslo",
  "changePassword.submitting": "Ukládání...",
  "changePassword.done": "Vaše heslo bylo změněno.",
  "changePassword.errorEmpty": "Zadejte nové heslo.",
  "changePassword.errorMismatch": "Nová hesla se neshodují.",
  "changePassword.errorGeneric":
    "Heslo se nepodařilo změnit. Zkuste to prosím znovu.",

  "userForm.name": "Jméno",
  "userForm.namePlaceholder": "jdoe",
  "userForm.password": "Heslo",
  "userForm.capabilities": "Oprávnění",
  "userForm.addSubmit": "Přidat uživatele",
  "userForm.editSubmit": "Uložit oprávnění",
  "userForm.submitting": "Ukládání...",
  "userForm.errorGeneric": "Uživatele se nepodařilo uložit. Zkuste to znovu.",

  "caps.role": "Role",
  "caps.roleAdmin": "Správce",
  "caps.roleUploader": "Nahrávající",
  "caps.roleMember": "Člen",
  "caps.roleCustom": "Vlastní",
  "caps.stream": "Streamovat a procházet knihovnu",
  "caps.upload": "Nahrávat soubory do knihovny",
  "caps.manage": "Spravovat kořenové složky a prohledávání",
  "caps.users": "Spravovat uživatelské účty",
  "caps.all": "Správce (všechna oprávnění)",
  "caps.allSupersedes": "Správce nahrazuje všechna ostatní oprávnění výše.",
};

export default cs;
