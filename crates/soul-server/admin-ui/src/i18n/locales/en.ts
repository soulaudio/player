// English catalog: the source of truth for every user-facing string in the
// admin UI. Every other locale mirrors these keys. Keys are namespaced by area.
import type { Catalog } from "../index";

const en: Catalog = {
  // Brand / product identity (not translated, but keyed so no string is hardcoded).
  "brand.name": "Soul Audio",
  "app.name": "Soul Server",

  // Shared controls and error suffixes.
  "common.cancel": "Cancel",
  "common.confirm": "Confirm",
  "common.remove": "Remove",
  "common.working": "Working...",
  "common.close": "Close",
  "common.done": "Done",
  "common.tryAgain": "Try again.",

  // Navigation.
  "nav.sections": "Admin sections",
  "nav.dashboard": "Dashboard",
  "nav.users": "Users",
  "nav.library": "Library",
  "nav.toggleSidebar": "Toggle sidebar",

  // Login.
  "login.title": "Sign in",
  "login.subtitle": "Enter your admin credentials to manage this server.",
  "login.username": "Username",
  "login.usernamePlaceholder": "admin",
  "login.password": "Password",
  "login.submit": "Sign in",
  "login.submitting": "Signing in...",
  "login.errorBadCredentials": "Incorrect username or password.",
  "login.errorThrottled": "Too many attempts, try again shortly.",
  "login.errorUnreachable": "Could not reach the server. Check your connection.",
  "login.errorGeneric": "Could not sign in. Try again.",

  // Account menu.
  "account.menu": "Account menu",
  "account.signedIn": "Signed in",
  "account.administrator": "Administrator",
  "account.noAccess": "No access",
  "account.appearance": "Appearance",
  "account.themeSystem": "System",
  "account.themeLight": "Light",
  "account.themeDark": "Dark",
  "account.language": "Language",
  "account.changePassword": "Change password",
  "account.signOut": "Sign out",

  // No-admin panel.
  "noAdmin.title": "You do not have admin access",
  "noAdmin.body":
    "Your account can sign in, but no one has granted it a management capability yet. Ask an administrator to add library or user management to your account.",

  // Dashboard.
  "dashboard.title": "Dashboard",
  "dashboard.subtitle": "Server status and library controls.",
  "dashboard.loading": "Loading status...",
  "dashboard.users": "Users",
  "dashboard.libraryRoots": "Library roots",
  "dashboard.uptime": "Uptime",
  "dashboard.v0Requests": "/v0 requests",
  "dashboard.dataServed": "Data served",
  "dashboard.rescan": "Rescan library",
  "dashboard.rescanning": "Rescanning...",
  "dashboard.rescanHint": "Walks the library roots again and rebuilds the index.",
  "dashboard.rescanned": "Rescanned. Library is now at index v{version}.",
  "dashboard.errorLoad": "Could not load server status. Try again.",
  "dashboard.errorRescan": "Could not rescan the library. Try again.",
  "dashboard.na": "n/a",

  // Users page.
  "users.title": "Users",
  "users.subtitle":
    "Accounts that can sign in to this server and the capabilities each one carries.",
  "users.loading": "Loading users...",
  "users.empty": "No users yet.",
  "users.addUser": "Add user",
  "users.addTitle": "Add user",
  "users.editTitle": "Edit capabilities for {name}",
  "users.columnName": "Name",
  "users.columnId": "ID",
  "users.columnCapabilities": "Capabilities",
  "users.columnActions": "Actions",
  "users.adminBadge": "Admin",
  "users.editCaps": "Edit caps",
  "users.resetPassword": "Reset password",
  "users.resetPasswordTitle": "Reset password for {name}",
  "users.resetNewPasswordLabel": "New password for {name}",
  "users.resetSubmit": "Reset password",
  "users.resetSubmitting": "Saving...",
  "users.resetDone": "Password for {name} has been reset.",
  "users.remove": "Remove",
  "users.removeTitle": "Remove user",
  "users.removeConfirm": "Remove {name}? This cannot be undone.",
  "users.selfEditCapsDisabled": "You cannot change your own capabilities.",
  "users.selfRemoveDisabled": "You cannot remove your own account.",
  "users.errorLoad": "Could not load users. Try again.",
  "users.errorRemove": "Could not remove the user. Try again.",
  "users.errorReset": "Could not reset the password. Try again.",

  // Library page.
  "library.title": "Library",
  "library.subtitle":
    "Manage where the server looks for audio and bring the index up to date.",
  "library.rootsHeading": "Roots",
  "library.loading": "Loading roots...",
  "library.noRoots": "No roots yet. Add one below to start indexing.",
  "library.addRootLabel": "Add a root",
  "library.addRootPlaceholder": "/mnt/music",
  "library.addRoot": "Add root",
  "library.adding": "Adding...",
  "library.removeRootTitle": "Remove root",
  "library.removeRootConfirm":
    "Remove root {path}? Tracks under it leave the library on the next rescan.",
  "library.rescan": "Rescan library",
  "library.rescanning": "Rescanning...",
  "library.rescanHint": "Walks every root again and brings the index up to date.",
  "library.rescanned": "Rescanned. Library is now at index v{version}.",
  "library.errorLoad": "Could not load the library roots. Try again.",
  "library.errorAddRoot": "Could not add the root. Try again.",
  "library.errorRemoveRoot": "Could not remove the root. Try again.",
  "library.errorRescan": "Could not rescan the library. Try again.",
  "library.uploadHeading": "Upload",
  "library.uploadTo": "Upload to",
  "library.dropzoneLabel": "Choose audio files to upload",
  "library.dropHere": "Drag audio files here, or",
  "library.browse": "browse",
  "library.dropToUpload": "Drop to upload",
  "library.sizeHint": "Up to 2 GiB per file.",
  "library.uploadOversized": "Over 2 GiB; the server will reject this file.",
  "library.uploadingAria": "Uploading {name}",
  "library.uploadedTo": "Uploaded to",
  "library.uploadedIndex": " (index v{version})",
  "library.uploadErrorAuth":
    "Your session expired. Sign in again to keep uploading.",
  "library.uploadErrorGeneric": "Could not upload this file. Try again.",

  // Change-password dialog.
  "changePassword.title": "Change password",
  "changePassword.current": "Current password",
  "changePassword.new": "New password",
  "changePassword.confirm": "Confirm new password",
  "changePassword.submit": "Change password",
  "changePassword.submitting": "Saving...",
  "changePassword.done": "Your password has been changed.",
  "changePassword.errorEmpty": "Enter a new password.",
  "changePassword.errorMismatch": "The new passwords do not match.",
  "changePassword.errorGeneric": "Could not change the password. Please try again.",

  // Add / edit user form.
  "userForm.name": "Name",
  "userForm.namePlaceholder": "jdoe",
  "userForm.password": "Password",
  "userForm.capabilities": "Capabilities",
  "userForm.addSubmit": "Add user",
  "userForm.editSubmit": "Save capabilities",
  "userForm.submitting": "Saving...",
  "userForm.errorGeneric": "Could not save the user. Try again.",

  // Capability picker.
  "caps.role": "Role",
  "caps.roleAdmin": "Admin",
  "caps.roleUploader": "Uploader",
  "caps.roleMember": "Member",
  "caps.roleCustom": "Custom",
  "caps.stream": "Stream and browse the library",
  "caps.upload": "Upload files to the library",
  "caps.manage": "Manage library roots and rescans",
  "caps.users": "Manage user accounts",
  "caps.all": "Administrator (every capability)",
  "caps.allSupersedes": "Administrator supersedes every other capability above.",
};

export default en;
