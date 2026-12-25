//! Who may use the bot's privileged commands.
//!
//! The configured allowlists always grant access. Otherwise the member needs
//! Administrator or Manage Server, read from the permission bits Discord sends
//! with an interaction.

use std::collections::BTreeSet;

/// Discord's Administrator permission.
pub const ADMINISTRATOR_PERMISSION: u64 = 1 << 3;
/// Discord's Manage Server permission.
pub const MANAGE_GUILD_PERMISSION: u64 = 1 << 5;

/// Whether these permission bits let a member manage the server. `None` means
/// Discord sent no bits, which grants nothing.
#[must_use]
pub const fn manages_guild(permissions: Option<u64>) -> bool {
    match permissions {
        Some(bits) => bits & (ADMINISTRATOR_PERMISSION | MANAGE_GUILD_PERMISSION) != 0,
        None => false,
    }
}

/// Whether `user_id` is on `admin_user_ids` or holds guild-management permissions.
#[must_use]
pub fn is_admin(admin_user_ids: &BTreeSet<i64>, user_id: i64, permissions: Option<u64>) -> bool {
    admin_user_ids.contains(&user_id) || manages_guild(permissions)
}

/// Who ran a command, as far as permissions go.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PermissionContext {
    pub user_id: u64,
    pub member_permissions: Option<u64>,
}

/// Admins are on the allowlist or manage the server.
#[must_use]
pub fn has_admin_permission(context: &PermissionContext, admin_user_ids: &[u64]) -> bool {
    admin_user_ids.contains(&context.user_id) || manages_guild(context.member_permissions)
}

/// Tax Men are admins or on the Tax Man allowlist.
#[must_use]
pub fn has_tax_man_permission(
    context: &PermissionContext,
    admin_user_ids: &[u64],
    tax_man_user_ids: &[u64],
) -> bool {
    has_admin_permission(context, admin_user_ids) || tax_man_user_ids.contains(&context.user_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADMINS: [u64; 1] = [101];
    const TAX_MEN: [u64; 1] = [303];

    fn context(user_id: u64, member_permissions: Option<u64>) -> PermissionContext {
        PermissionContext {
            user_id,
            member_permissions,
        }
    }

    #[test]
    fn administrator_or_manage_server_manages_the_guild() {
        const KICK_MEMBERS: u64 = 1 << 1;
        assert!(manages_guild(Some(ADMINISTRATOR_PERMISSION)));
        assert!(manages_guild(Some(MANAGE_GUILD_PERMISSION | KICK_MEMBERS)));
        assert!(!manages_guild(Some(KICK_MEMBERS)));
        assert!(!manages_guild(Some(0)));
        assert!(!manages_guild(None));
    }

    #[test]
    fn admins_are_listed_or_manage_the_guild() {
        assert!(has_admin_permission(&context(101, None), &ADMINS));
        assert!(has_admin_permission(&context(101, Some(0)), &ADMINS));
        let manager = context(202, Some(MANAGE_GUILD_PERMISSION));
        assert!(has_admin_permission(&manager, &[]));
        assert!(!has_admin_permission(&context(202, Some(0)), &ADMINS));
        assert!(!has_admin_permission(&context(202, None), &[]));
    }

    #[test]
    fn tax_men_are_admins_or_listed() {
        assert!(has_tax_man_permission(
            &context(303, None),
            &ADMINS,
            &TAX_MEN
        ));
        assert!(has_tax_man_permission(
            &context(101, None),
            &ADMINS,
            &TAX_MEN
        ));
        assert!(!has_tax_man_permission(
            &context(202, None),
            &ADMINS,
            &TAX_MEN
        ));
        assert!(
            !has_admin_permission(&context(303, None), &ADMINS),
            "a Tax Man is not an admin"
        );
    }
}
