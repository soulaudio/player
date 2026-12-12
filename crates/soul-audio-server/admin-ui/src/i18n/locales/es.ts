// Spanish catalog. Mirrors the keys in en.ts (the source of truth).
import type { Catalog } from "../index";

const es: Catalog = {
  // Folder upload + library delete.
  "library.or": "o",
  "library.browseFolder": "una carpeta",
  "library.dropzoneFolderLabel": "Elegir una carpeta para subir",
  "library.uploadRescanning": "Indexando los archivos subidos...",
  "library.uploadRescanned": "Biblioteca actualizada (índice v{version}).",
  "library.uploadRescanFailed":
    "Subido, pero el índice de la biblioteca no se actualizó. Vuelve a escanear desde Administrar.",
  "library.deleteAlbum": "Eliminar álbum",
  "library.deleteTrack": "Eliminar pista",
  "library.deleteAlbumConfirm":
    '¿Eliminar permanentemente "{title}" y sus {count} pistas del servidor? Esto no se puede deshacer.',
  "library.deleteTrackConfirm":
    '¿Eliminar permanentemente "{title}" del servidor? Esto no se puede deshacer.',
  "library.deleteError": "No se pudo eliminar. Inténtalo de nuevo.",
  "brand.name": "Soul Audio",
  "app.name": "Soul Audio Server",

  "common.cancel": "Cancelar",
  "common.confirm": "Confirmar",
  "common.remove": "Eliminar",
  "common.working": "Procesando...",
  "common.close": "Cerrar",
  "common.done": "Listo",
  "common.tryAgain": "Inténtalo de nuevo.",

  "nav.sections": "Secciones de administración",
  "nav.dashboard": "Panel",
  "nav.users": "Usuarios",
  "nav.library": "Biblioteca",
  "nav.toggleSidebar": "Alternar barra lateral",

  "login.title": "Iniciar sesión",
  "login.subtitle":
    "Introduce tus credenciales de administrador para gestionar este servidor.",
  "login.username": "Usuario",
  "login.usernamePlaceholder": "admin",
  "login.password": "Contraseña",
  "login.submit": "Iniciar sesión",
  "login.submitting": "Iniciando sesión...",
  "login.errorBadCredentials": "Usuario o contraseña incorrectos.",
  "login.errorThrottled":
    "Demasiados intentos, inténtalo de nuevo en breve.",
  "login.errorUnreachable":
    "No se pudo conectar con el servidor. Comprueba tu conexión.",
  "login.errorGeneric": "No se pudo iniciar sesión. Inténtalo de nuevo.",

  "account.menu": "Menú de cuenta",
  "account.signedIn": "Sesión iniciada",
  "account.administrator": "Administrador",
  "account.noAccess": "Sin acceso",
  "account.appearance": "Apariencia",
  "account.themeSystem": "Sistema",
  "account.themeLight": "Claro",
  "account.themeDark": "Oscuro",
  "account.language": "Idioma",
  "account.changePassword": "Cambiar contraseña",
  "account.signOut": "Cerrar sesión",

  "noAdmin.title": "No tienes acceso de administrador",
  "noAdmin.body":
    "Tu cuenta puede iniciar sesión, pero todavía no se le ha concedido ninguna capacidad de gestión. Pide a un administrador que añada la gestión de la biblioteca o de usuarios a tu cuenta.",

  "dashboard.title": "Panel",
  "dashboard.subtitle": "Estado del servidor y controles de la biblioteca.",
  "dashboard.loading": "Cargando estado...",
  "dashboard.users": "Usuarios",
  "dashboard.libraryRoots": "Carpetas raíz",
  "dashboard.uptime": "Tiempo activo",
  "dashboard.mediaRequests": "Peticiones de medios",
  "dashboard.sectionUsage": "Uso",
  "dashboard.sectionOperations": "Operaciones",
  "dashboard.tracks": "Pistas",
  "dashboard.albums": "Álbumes",
  "dashboard.artists": "Artistas",
  "dashboard.genres": "Géneros",
  "dashboard.libraryTime": "Duración",
  "dashboard.serverVersion": "Versión del servidor",
  "dashboard.dataServed": "Datos servidos",
  "dashboard.rescan": "Volver a escanear",
  "dashboard.rescanning": "Escaneando...",
  "dashboard.rescanHint":
    "Recorre de nuevo las carpetas de la biblioteca y reconstruye el índice.",
  "dashboard.rescanned":
    "Escaneado de nuevo. La biblioteca está ahora en el índice v{version}.",
  "dashboard.errorLoad":
    "No se pudo cargar el estado del servidor. Inténtalo de nuevo.",
  "dashboard.errorRescan":
    "No se pudo volver a escanear la biblioteca. Inténtalo de nuevo.",
  "dashboard.na": "n/d",

  "users.title": "Usuarios",
  "users.subtitle":
    "Cuentas que pueden iniciar sesión en este servidor y las capacidades que tiene cada una.",
  "users.loading": "Cargando usuarios...",
  "users.empty": "Aún no hay usuarios.",
  "users.addUser": "Añadir usuario",
  "users.addTitle": "Añadir usuario",
  "users.editTitle": "Editar capacidades de {name}",
  "users.columnName": "Nombre",
  "users.columnId": "ID",
  "users.columnCapabilities": "Capacidades",
  "users.columnActions": "Acciones",
  "users.adminBadge": "Admin",
  "users.editCaps": "Editar capacidades",
  "users.resetPassword": "Restablecer contraseña",
  "users.resetPasswordTitle": "Restablecer la contraseña de {name}",
  "users.resetNewPasswordLabel": "Nueva contraseña para {name}",
  "users.resetSubmit": "Restablecer contraseña",
  "users.resetSubmitting": "Guardando...",
  "users.resetDone": "La contraseña de {name} se ha restablecido.",
  "users.remove": "Eliminar",
  "users.removeTitle": "Eliminar usuario",
  "users.removeConfirm": "¿Eliminar a {name}? Esto no se puede deshacer.",
  "users.selfEditCapsDisabled": "No puedes cambiar tus propias capacidades.",
  "users.selfRemoveDisabled": "No puedes eliminar tu propia cuenta.",
  "users.errorLoad": "No se pudieron cargar los usuarios. Inténtalo de nuevo.",
  "users.errorRemove": "No se pudo eliminar el usuario. Inténtalo de nuevo.",
  "users.errorReset":
    "No se pudo restablecer la contraseña. Inténtalo de nuevo.",

  "library.title": "Biblioteca",
  "library.subtitle":
    "Gestiona dónde busca audio el servidor y mantén el índice al día.",
  "library.rootsHeading": "Carpetas raíz",
  "library.loading": "Cargando carpetas raíz...",
  "library.noRoots":
    "Aún no hay carpetas raíz. Añade una abajo para empezar a indexar.",
  "library.addRootLabel": "Añadir una carpeta raíz",
  "library.addRootPlaceholder": "/mnt/music",
  "library.addRoot": "Añadir carpeta raíz",
  "library.adding": "Añadiendo...",
  "library.removeRootTitle": "Eliminar carpeta raíz",
  "library.removeRootConfirm":
    "¿Eliminar la carpeta raíz {path}? Las pistas que contiene saldrán de la biblioteca en el próximo escaneo.",
  "library.rescan": "Volver a escanear",
  "library.rescanning": "Escaneando...",
  "library.rescanHint":
    "Recorre de nuevo cada carpeta raíz y mantiene el índice al día.",
  "library.rescanned":
    "Escaneado de nuevo. La biblioteca está ahora en el índice v{version}.",
  "library.errorLoad":
    "No se pudieron cargar las carpetas raíz de la biblioteca. Inténtalo de nuevo.",
  "library.errorAddRoot":
    "No se pudo añadir la carpeta raíz. Inténtalo de nuevo.",
  "library.errorRemoveRoot":
    "No se pudo eliminar la carpeta raíz. Inténtalo de nuevo.",
  "library.errorRescan":
    "No se pudo volver a escanear la biblioteca. Inténtalo de nuevo.",
  "library.uploadHeading": "Subir",
  "library.uploadTo": "Subir a",
  "library.dropzoneLabel": "Elegir archivos de audio para subir",
  "library.dropHere": "Arrastra aquí archivos de audio, o",
  "library.browse": "examinar",
  "library.dropToUpload": "Suelta para subir",
  "library.sizeHint": "Hasta 2 GiB por archivo.",
  "library.uploadOversized": "Más de 2 GiB; el servidor rechazará este archivo.",
  "library.uploadingAria": "Subiendo {name}",
  "library.uploadedTo": "Subido a",
  "library.uploadedIndex": " (índice v{version})",
  "library.uploadErrorAuth":
    "Tu sesión ha caducado. Vuelve a iniciar sesión para seguir subiendo.",
  "library.uploadErrorGeneric":
    "No se pudo subir este archivo. Inténtalo de nuevo.",

  "changePassword.title": "Cambiar contraseña",
  "changePassword.current": "Contraseña actual",
  "changePassword.new": "Nueva contraseña",
  "changePassword.confirm": "Confirmar nueva contraseña",
  "changePassword.submit": "Cambiar contraseña",
  "changePassword.submitting": "Guardando...",
  "changePassword.done": "Tu contraseña se ha cambiado.",
  "changePassword.errorEmpty": "Introduce una nueva contraseña.",
  "changePassword.errorMismatch": "Las nuevas contraseñas no coinciden.",
  "changePassword.errorGeneric":
    "No se pudo cambiar la contraseña. Inténtalo de nuevo.",

  "userForm.name": "Nombre",
  "userForm.namePlaceholder": "jdoe",
  "userForm.password": "Contraseña",
  "userForm.capabilities": "Capacidades",
  "userForm.addSubmit": "Añadir usuario",
  "userForm.editSubmit": "Guardar capacidades",
  "userForm.submitting": "Guardando...",
  "userForm.errorGeneric": "No se pudo guardar el usuario. Inténtalo de nuevo.",

  "caps.role": "Rol",
  "caps.roleAdmin": "Admin",
  "caps.roleUploader": "Cargador",
  "caps.roleMember": "Miembro",
  "caps.roleCustom": "Personalizado",
  "caps.stream": "Reproducir y explorar la biblioteca",
  "caps.upload": "Subir archivos a la biblioteca",
  "caps.manage": "Gestionar carpetas raíz y reescaneos",
  "caps.users": "Gestionar cuentas de usuario",
  "caps.all": "Administrador (todas las capacidades)",
  "caps.allSupersedes":
    "El administrador reemplaza todas las demás capacidades de arriba.",
  "library.browseTab": "Explorar",
  "library.foldersTab": "Carpetas",
  "library.manageTab": "Gestionar",
  "library.searchPlaceholder": "Buscar pistas, álbumes, artistas",
  "library.browseLoading": "Cargando biblioteca...",
  "library.browseError":
    "No se pudo cargar la biblioteca. Inténtalo de nuevo.",
  "library.noResults": "Sin resultados.",
  "library.sectionAlbums": "Álbumes",
  "library.sectionTracks": "Pistas",
  "library.sectionArtists": "Artistas",
  "library.nTracks": "{count} pistas",
  "library.unknownTitle": "Sin título",
  "library.unknownArtist": "Artista desconocido",
  "library.unknownAlbum": "Álbum desconocido",
  "library.detailArtist": "Artista",
  "library.detailAlbum": "Álbum",
  "library.detailAlbumArtist": "Artista del álbum",
  "library.detailGenre": "Género",
  "library.detailYear": "Año",
  "library.detailTrackNo": "Pista",
  "library.detailDisc": "Disco",
  "library.detailDuration": "Duración",
  "library.detailFormat": "Formato",
  "library.detailPath": "Ruta",
  "library.detailSize": "Tamaño",
  "library.foldersLoading": "Cargando...",
  "library.folderEmpty": "Carpeta vacía",
  "library.uploadingN": "Subiendo {count}...",
  "library.uploadFailed": "Error al subir. Inténtalo de nuevo.",
  "library.dropHint":
    "Arrastra archivos de audio a una carpeta para subirlos allí.",
  "library.backToLibrary": "Volver a la biblioteca",
};

export default es;
