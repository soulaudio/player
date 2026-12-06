//! Per-command logic for the user-management commands. Each function takes the
//! shared [`Ctx`](super::Ctx) and returns a [`CommandOutput`](super::CommandOutput)
//! or a [`CommandError`](super::CommandError); [`AdminCommand::run`](super::AdminCommand::run)
//! is the only caller.

use crate::capability::Capability;
use crate::command::{CommandError, CommandOutput, Ctx};
use crate::domain::UserId;

/// The target user's current capabilities, or `None` if no such user exists.
fn target_caps(ctx: &Ctx, id: UserId) -> Option<Vec<Capability>> {
    ctx.users
        .list()
        .into_iter()
        .find(|u| u.id == id)
        .map(|u| u.caps)
}

/// How many users currently hold the `All` capability (the administrators).
fn admin_count(ctx: &Ctx) -> usize {
    ctx.users
        .list()
        .iter()
        .filter(|u| u.caps.contains(&Capability::All))
        .count()
}

/// `user-add`: create a user, then report the capabilities actually stored
/// (so the first-user `*` override is visible to the caller).
pub(super) fn add(
    ctx: &Ctx,
    name: &str,
    password: &str,
    caps: &[Capability],
) -> Result<CommandOutput, CommandError> {
    if name.trim().is_empty() {
        return Err(CommandError::BadRequest(
            "user name must not be empty".into(),
        ));
    }
    if password.is_empty() {
        return Err(CommandError::BadRequest(
            "password must not be empty".into(),
        ));
    }
    let name = name.trim();
    if !ctx.actor.holds_all_of(caps) {
        return Err(CommandError::Forbidden(
            "cannot grant capabilities you do not hold".into(),
        ));
    }
    let id = ctx
        .users
        .add_user(name, password, caps)
        .map_err(|e| CommandError::Conflict(e.to_string()))?;
    let caps = ctx
        .users
        .list()
        .into_iter()
        .find(|u| u.id == id)
        .map(|u| u.caps)
        .unwrap_or_default();
    Ok(CommandOutput::UserCreated {
        id,
        name: name.to_string(),
        caps,
    })
}

/// `user-list`.
pub(super) fn list(ctx: &Ctx) -> Result<CommandOutput, CommandError> {
    Ok(CommandOutput::Users {
        users: ctx.users.list(),
    })
}

/// `user-remove`: not-found when the id matched nothing, forbidden when the
/// target holds capabilities the actor does not, and conflict when the
/// target is the sole remaining `All` holder.
pub(super) fn remove(ctx: &Ctx, id: UserId) -> Result<CommandOutput, CommandError> {
    let Some(current) = target_caps(ctx, id) else {
        return Err(CommandError::NotFound);
    };
    if !ctx.actor.holds_all_of(&current) {
        return Err(CommandError::Forbidden(
            "cannot remove a user whose capabilities you do not hold".into(),
        ));
    }
    if current.contains(&Capability::All) && admin_count(ctx) == 1 {
        return Err(CommandError::Conflict(
            "cannot remove the last administrator".into(),
        ));
    }
    if ctx.users.remove(id).map_err(CommandError::Other)? {
        Ok(CommandOutput::Done)
    } else {
        Err(CommandError::NotFound)
    }
}

/// `user-passwd`: rejects changing the password of a user whose capabilities
/// the actor does not hold.
pub(super) fn passwd(
    ctx: &Ctx,
    id: UserId,
    new_password: &str,
) -> Result<CommandOutput, CommandError> {
    if new_password.is_empty() {
        return Err(CommandError::BadRequest(
            "password must not be empty".into(),
        ));
    }
    let Some(current) = target_caps(ctx, id) else {
        return Err(CommandError::NotFound);
    };
    if !ctx.actor.holds_all_of(&current) {
        return Err(CommandError::Forbidden(
            "cannot change the password of a user whose capabilities you do not hold".into(),
        ));
    }
    if ctx
        .users
        .set_password(id, new_password)
        .map_err(CommandError::Other)?
    {
        Ok(CommandOutput::Done)
    } else {
        Err(CommandError::NotFound)
    }
}

/// `user-set-caps`: rejects self-targeting, granting caps the actor lacks,
/// acting on a more-privileged target, and downgrading the last
/// administrator.
pub(super) fn set_caps(
    ctx: &Ctx,
    id: UserId,
    caps: &[Capability],
) -> Result<CommandOutput, CommandError> {
    if ctx.actor.user_id() == Some(id) {
        return Err(CommandError::Forbidden(
            "cannot change your own capabilities".into(),
        ));
    }
    if !ctx.actor.holds_all_of(caps) {
        return Err(CommandError::Forbidden(
            "cannot grant capabilities you do not hold".into(),
        ));
    }
    let Some(current) = target_caps(ctx, id) else {
        return Err(CommandError::NotFound);
    };
    if !ctx.actor.holds_all_of(&current) {
        return Err(CommandError::Forbidden(
            "cannot modify a user whose capabilities you do not hold".into(),
        ));
    }
    if current.contains(&Capability::All)
        && !caps.contains(&Capability::All)
        && admin_count(ctx) == 1
    {
        return Err(CommandError::Conflict(
            "cannot downgrade the last administrator".into(),
        ));
    }
    if ctx.users.set_caps(id, caps).map_err(CommandError::Other)? {
        Ok(CommandOutput::Done)
    } else {
        Err(CommandError::NotFound)
    }
}
