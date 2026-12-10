//! Non-login surface identity links (`user_surface_links`).
//!
//! Links external surface actors (for example a home-workspace Slack user ID)
//! to active Console users whose verified SSO identity matches the actor's
//! email. Kept separate from `user_identities` so surface links can never
//! authenticate a Console sign-in while still powering owner-only OAuth
//! credentials, personal OAuth reconciliation, personal SSH keys, scheduled
//! task DM delivery, and `console_user` Slack metadata.

use sqlx::{PgConnection, PgPool};

use crate::areas::automation::slack_id_valid;
use crate::{Result, SYSTEM_USER_EMAIL, slack_bot_home_team};

/// Supported SSO login providers eligible for verified-email surface linking.
const VERIFIED_SSO_PROVIDERS: [&str; 3] = ["okta", "google", "slack"];

/// A verified surface actor claim minted only by a trusted ingress boundary
/// (never from untyped workflow or replayed execution metadata).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedSurfaceClaim {
    pub provider: String,
    pub subject: String,
    pub team_id: Option<String>,
    pub email: Option<String>,
}

impl VerifiedSurfaceClaim {
    /// Construct a Slack surface claim from authenticated Slack ingress fields.
    pub fn slack(
        subject: impl Into<String>,
        team_id: impl Into<String>,
        email: impl Into<String>,
    ) -> Self {
        Self {
            provider: "slack".to_owned(),
            subject: subject.into().trim().to_owned(),
            team_id: Some(team_id.into().trim().to_owned()),
            email: Some(email.into().trim().to_owned()),
        }
    }
}

/// Reason a surface claim could not be linked because it conflicts with
/// existing identity state. Conflicts are never overwritten.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceLinkConflictReason {
    SubjectLinkedToOtherUser,
    TeamMismatch,
    UserLinkedToOtherSubject,
}

/// Reason a surface claim was skipped without writing a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceLinkSkipReason {
    UnsupportedProvider,
    InvalidSubject,
    InvalidTeamId,
    MissingOrInvalidEmail,
    EmailDomainNotAllowed,
    NotHomeTeam,
    NoMatchingUser,
    AmbiguousUser,
}

/// Outcome of [`ensure_verified_surface_link`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceLinkOutcome {
    /// `(provider, subject)` was already linked with a matching team; no DB
    /// writes were performed.
    AlreadyLinked { user_id: i64 },
    /// A new `user_surface_links` row was inserted and affected principals and
    /// personal SSH keys were reconciled in the same transaction.
    Linked {
        user_id: i64,
        link_id: i64,
        reconciled_principals: usize,
        ssh_keys_granted: usize,
    },
    /// Conflicting identity state prevented linking; nothing was overwritten.
    Conflict { reason: SurfaceLinkConflictReason },
    /// Claim did not qualify for linking.
    Skipped { reason: SurfaceLinkSkipReason },
}

impl SurfaceLinkOutcome {
    /// Whether this call inserted a new surface link (and therefore may have
    /// created new grants on an already-bound warm sandbox).
    pub const fn created_new_link(self) -> bool {
        matches!(self, Self::Linked { .. })
    }
}

/// Parse a comma- or whitespace-separated email domain allowlist (matching
/// `CENTAUR_CONSOLE_SSO_EMAIL_DOMAINS`).
pub fn parse_email_domains(raw: &str) -> Vec<String> {
    raw.split(|character: char| character == ',' || character.is_whitespace())
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
        .collect()
}

/// Whether `email` is permitted by `allowed_domains`. An empty allowlist
/// permits every email (matching Console SSO domain enforcement).
pub fn email_domain_allowed(email: Option<&str>, allowed_domains: &[String]) -> bool {
    if allowed_domains.is_empty() {
        return true;
    }
    let email = email.unwrap_or_default().trim().to_ascii_lowercase();
    let domain = email
        .split_once('@')
        .map_or(email.as_str(), |(_, domain)| domain);
    allowed_domains.iter().any(|allowed| allowed == domain)
}

/// Whether `value` is a valid human Slack user ID (`U...` or `W...`, at least
/// 9 uppercase alphanumeric characters). Excludes the synthetic `USLACK` bot
/// identity.
pub fn valid_slack_human_user_id(value: &str) -> bool {
    slack_id_valid(value, b"UW")
}

/// Whether `value` is a valid Slack workspace/org ID (`T...` or `E...`, at
/// least 9 uppercase alphanumeric characters).
pub fn valid_slack_team_id(value: &str) -> bool {
    slack_id_valid(value, b"TE")
}

fn normalized_email(raw: Option<&str>) -> Option<String> {
    let email = raw?.trim().to_ascii_lowercase();
    let (local, domain) = email.split_once('@')?;
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return None;
    }
    Some(email)
}

fn normalized_team_eq(existing: Option<&str>, expected: &str) -> bool {
    existing
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some_and(|value| value.eq_ignore_ascii_case(expected))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UniqueUserMatch {
    None,
    Unique(i64),
    Ambiguous,
}

/// Whether `team_id` belongs to a workspace the Slack bot is in (in-connection
/// variant of [`slack_bot_home_team`]).
pub(crate) async fn slack_bot_home_team_in_conn(
    conn: &mut PgConnection,
    team_id: &str,
) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM slack_bot_channels WHERE team_id = $1)")
            .bind(team_id)
            .fetch_one(&mut *conn)
            .await?,
    )
}

/// Look up the unique active Console user holding a verified SSO identity
/// (`okta`, `google`, or `slack`) with `email`.
pub(crate) async fn find_unique_verified_sso_user_by_email(
    conn: &mut PgConnection,
    email: &str,
) -> Result<UniqueUserMatch> {
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT u.id \
         FROM public.users u \
         JOIN public.user_identities ui ON ui.user_id = u.id \
         WHERE u.status = 'active' \
           AND lower(btrim(u.email)) <> lower($2) \
           AND ui.email_verified = true \
           AND ui.provider = ANY($3) \
           AND lower(btrim(ui.email)) = lower(btrim($1)) \
         ORDER BY u.id \
         LIMIT 2",
    )
    .bind(email)
    .bind(SYSTEM_USER_EMAIL)
    .bind(&VERIFIED_SSO_PROVIDERS[..])
    .fetch_all(&mut *conn)
    .await?;
    Ok(match ids.as_slice() {
        [] => UniqueUserMatch::None,
        [user_id] => UniqueUserMatch::Unique(*user_id),
        _ => UniqueUserMatch::Ambiguous,
    })
}

/// Look up the unique active Console user already linked to `(slack_user_id,
/// slack_team_id)` via `user_surface_links` or `user_identities`.
pub(crate) async fn find_active_slack_linked_user(
    conn: &mut PgConnection,
    slack_user_id: &str,
    slack_team_id: &str,
) -> Result<Option<i64>> {
    let subject = slack_user_id.trim();
    let team_id = slack_team_id.trim();
    if !valid_slack_human_user_id(subject) || !valid_slack_team_id(team_id) {
        return Ok(None);
    }
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT linked.user_id \
         FROM ( \
             SELECT user_id FROM public.user_surface_links \
             WHERE provider = 'slack' \
               AND lower(btrim(subject)) = lower($1) \
               AND lower(btrim(team_id)) = lower($2) \
             UNION \
             SELECT user_id FROM public.user_identities \
             WHERE provider = 'slack' \
               AND lower(btrim(subject)) = lower($1) \
               AND lower(btrim(team_id)) = lower($2) \
         ) linked \
         JOIN public.users u ON u.id = linked.user_id \
         WHERE u.status = 'active' \
           AND lower(btrim(u.email)) <> lower($3) \
         ORDER BY linked.user_id \
         LIMIT 2",
    )
    .bind(subject)
    .bind(team_id)
    .bind(SYSTEM_USER_EMAIL)
    .fetch_all(&mut *conn)
    .await?;
    Ok(match ids.as_slice() {
        [user_id] => Some(*user_id),
        _ => None,
    })
}

/// Resolve or create a non-login `user_surface_links` row from a trusted
/// ingress [`VerifiedSurfaceClaim`].
///
/// Fast path performs only read-only checks and returns [`SurfaceLinkOutcome::AlreadyLinked`]
/// without writing when `(provider, subject)` is already linked with a matching
/// team. Conflicting user or team bindings are refused without overwriting.
///
/// On first link, locks the target `users` row `FOR UPDATE`, inserts the
/// `user_surface_links` row (`ON CONFLICT DO NOTHING`), updates unset
/// `principals.console_user_id` on matching `slack_dm` principals, backfills
/// unset Slack identity fields on the user's `console_user` principal, runs
/// credential reconciliation for affected principals, and applies personal SSH
/// key grants — all within a single transaction.
pub async fn ensure_verified_surface_link(
    pool: &PgPool,
    claim: &VerifiedSurfaceClaim,
    allowed_domains: &[String],
) -> Result<SurfaceLinkOutcome> {
    let provider = claim.provider.trim().to_ascii_lowercase();
    if provider != "slack" {
        return Ok(SurfaceLinkOutcome::Skipped {
            reason: SurfaceLinkSkipReason::UnsupportedProvider,
        });
    }
    let subject = claim.subject.trim();
    if !valid_slack_human_user_id(subject) {
        return Ok(SurfaceLinkOutcome::Skipped {
            reason: SurfaceLinkSkipReason::InvalidSubject,
        });
    }
    let Some(team_id) = claim
        .team_id
        .as_deref()
        .map(str::trim)
        .filter(|value| valid_slack_team_id(value))
    else {
        return Ok(SurfaceLinkOutcome::Skipped {
            reason: SurfaceLinkSkipReason::InvalidTeamId,
        });
    };

    // Fast path: check existing `user_surface_links` and `user_identities`
    // before opening a write transaction.
    let existing_link: Option<(i64, Option<String>)> = sqlx::query_as(
        "SELECT user_id, team_id FROM public.user_surface_links \
         WHERE provider = 'slack' AND subject = $1",
    )
    .bind(subject)
    .fetch_optional(pool)
    .await?;
    let existing_identity: Option<(i64, Option<String>)> = sqlx::query_as(
        "SELECT user_id, team_id FROM public.user_identities \
         WHERE provider = 'slack' AND subject = $1",
    )
    .bind(subject)
    .fetch_optional(pool)
    .await?;

    if let Some((link_user_id, link_team_id)) = existing_link {
        if !normalized_team_eq(link_team_id.as_deref(), team_id) {
            return Ok(SurfaceLinkOutcome::Conflict {
                reason: SurfaceLinkConflictReason::TeamMismatch,
            });
        }
        if let Some((ident_user_id, ident_team_id)) = existing_identity {
            if ident_user_id != link_user_id {
                return Ok(SurfaceLinkOutcome::Conflict {
                    reason: SurfaceLinkConflictReason::SubjectLinkedToOtherUser,
                });
            }
            if ident_team_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|value| !value.is_empty() && !value.eq_ignore_ascii_case(team_id))
            {
                return Ok(SurfaceLinkOutcome::Conflict {
                    reason: SurfaceLinkConflictReason::TeamMismatch,
                });
            }
        }
        return Ok(SurfaceLinkOutcome::AlreadyLinked {
            user_id: link_user_id,
        });
    }

    let mut existing_identity_user_without_team: Option<i64> = None;
    if let Some((ident_user_id, ident_team_id)) = existing_identity {
        let existing_team = ident_team_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        match existing_team {
            Some(existing_team) if existing_team.eq_ignore_ascii_case(team_id) => {
                return Ok(SurfaceLinkOutcome::AlreadyLinked {
                    user_id: ident_user_id,
                });
            }
            Some(_) => {
                return Ok(SurfaceLinkOutcome::Conflict {
                    reason: SurfaceLinkConflictReason::TeamMismatch,
                });
            }
            None => {
                existing_identity_user_without_team = Some(ident_user_id);
            }
        }
    }

    // Match path: validate email, SSO domain allowlist, server-side home team,
    // and unique active verified-SSO Console user.
    let Some(email) = normalized_email(claim.email.as_deref()) else {
        return Ok(SurfaceLinkOutcome::Skipped {
            reason: SurfaceLinkSkipReason::MissingOrInvalidEmail,
        });
    };
    if !email_domain_allowed(Some(&email), allowed_domains) {
        return Ok(SurfaceLinkOutcome::Skipped {
            reason: SurfaceLinkSkipReason::EmailDomainNotAllowed,
        });
    }
    if !slack_bot_home_team(pool, team_id).await? {
        return Ok(SurfaceLinkOutcome::Skipped {
            reason: SurfaceLinkSkipReason::NotHomeTeam,
        });
    }

    let mut conn = pool.acquire().await?;
    let user_id = match find_unique_verified_sso_user_by_email(&mut conn, &email).await? {
        UniqueUserMatch::None => {
            return Ok(SurfaceLinkOutcome::Skipped {
                reason: SurfaceLinkSkipReason::NoMatchingUser,
            });
        }
        UniqueUserMatch::Ambiguous => {
            return Ok(SurfaceLinkOutcome::Skipped {
                reason: SurfaceLinkSkipReason::AmbiguousUser,
            });
        }
        UniqueUserMatch::Unique(user_id) => user_id,
    };
    drop(conn);

    if let Some(ident_user_id) = existing_identity_user_without_team
        && ident_user_id != user_id
    {
        return Ok(SurfaceLinkOutcome::Conflict {
            reason: SurfaceLinkConflictReason::SubjectLinkedToOtherUser,
        });
    }

    let mut tx = pool.begin().await?;
    // Serialize against concurrent OAuth connect and dual-subject link races.
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM public.users WHERE id = $1 FOR UPDATE")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
    if status.as_deref() != Some("active") {
        tx.rollback().await?;
        return Ok(SurfaceLinkOutcome::Skipped {
            reason: SurfaceLinkSkipReason::NoMatchingUser,
        });
    }

    // Refuse linking if the user already has a different Slack SSO identity
    // in `user_identities`, which would make `unambiguous_slack_identity`
    // ambiguous across the two tables.
    let conflicting_identity: bool = sqlx::query_scalar(
        "SELECT EXISTS ( \
             SELECT 1 FROM public.user_identities \
             WHERE user_id = $1 AND provider = 'slack' \
               AND btrim(subject) <> '' AND team_id IS NOT NULL AND btrim(team_id) <> '' \
               AND (lower(btrim(subject)) <> lower($2) OR lower(btrim(team_id)) <> lower($3)) \
         )",
    )
    .bind(user_id)
    .bind(subject)
    .bind(team_id)
    .fetch_one(&mut *tx)
    .await?;
    if conflicting_identity {
        tx.rollback().await?;
        return Ok(SurfaceLinkOutcome::Conflict {
            reason: SurfaceLinkConflictReason::UserLinkedToOtherSubject,
        });
    }

    let inserted_id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO public.user_surface_links \
             (user_id, provider, subject, team_id, email, source, created_at, updated_at) \
         VALUES ($1, 'slack', $2, $3, $4, 'verified_email_match', now(), now()) \
         ON CONFLICT DO NOTHING \
         RETURNING id",
    )
    .bind(user_id)
    .bind(subject)
    .bind(team_id)
    .bind(&email)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(link_id) = inserted_id else {
        // Distinguish winning race with identical link vs true conflict.
        let raced: Option<(i64, Option<String>)> = sqlx::query_as(
            "SELECT user_id, team_id FROM public.user_surface_links \
             WHERE provider = 'slack' AND subject = $1",
        )
        .bind(subject)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        return Ok(match raced {
            Some((existing_uid, existing_team)) => {
                if existing_uid != user_id {
                    SurfaceLinkOutcome::Conflict {
                        reason: SurfaceLinkConflictReason::SubjectLinkedToOtherUser,
                    }
                } else if !normalized_team_eq(existing_team.as_deref(), team_id) {
                    SurfaceLinkOutcome::Conflict {
                        reason: SurfaceLinkConflictReason::TeamMismatch,
                    }
                } else {
                    SurfaceLinkOutcome::AlreadyLinked { user_id }
                }
            }
            None => SurfaceLinkOutcome::Conflict {
                reason: SurfaceLinkConflictReason::UserLinkedToOtherSubject,
            },
        });
    };

    // Align `principals.console_user_id` on matching `slack_dm` principals
    // when unset, and backfill Slack metadata on the user's `console_user`
    // principal when unset.
    sqlx::query(
        "UPDATE public.principals \
         SET console_user_id = $1, updated_at = now() \
         WHERE kind = 'slack_dm' \
           AND console_user_id IS NULL \
           AND lower(btrim(slack_user_id)) = lower($2) \
           AND lower(btrim(slack_team_id)) = lower($3)",
    )
    .bind(user_id)
    .bind(subject)
    .bind(team_id)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE public.principals \
         SET slack_user_id = COALESCE(slack_user_id, $2), \
             slack_team_id = COALESCE(slack_team_id, $3), \
             updated_at = now() \
         WHERE kind = 'console_user' \
           AND console_user_id = $1 \
           AND (slack_user_id IS NULL OR slack_team_id IS NULL)",
    )
    .bind(user_id)
    .bind(subject)
    .bind(team_id)
    .execute(&mut *tx)
    .await?;

    let principal_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM public.principals \
         WHERE (kind = 'console_user' AND console_user_id = $1) \
            OR (kind = 'slack_dm' \
                AND lower(btrim(slack_user_id)) = lower($2) \
                AND lower(btrim(slack_team_id)) = lower($3)) \
         ORDER BY id",
    )
    .bind(user_id)
    .bind(subject)
    .bind(team_id)
    .fetch_all(&mut *tx)
    .await?;

    for principal_id in &principal_ids {
        crate::areas::reconciliation::apply_for_principal(&mut tx, *principal_id).await?;
    }

    let ssh_keys_granted =
        crate::areas::automation::apply_personal_ssh_key_grants_in_tx(&mut tx, user_id).await?;

    tx.commit().await?;
    Ok(SurfaceLinkOutcome::Linked {
        user_id,
        link_id,
        reconciled_principals: principal_ids.len(),
        ssh_keys_granted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_domain_allowlist_matches_console_sso_semantics() {
        let domains = parse_email_domains("example.com, Corp.Example ");
        assert_eq!(domains, vec!["example.com", "corp.example"]);
        assert!(email_domain_allowed(Some("ada@example.com"), &domains));
        assert!(email_domain_allowed(Some("ADA@CORP.EXAMPLE"), &domains));
        assert!(!email_domain_allowed(Some("ada@other.example"), &domains));
        assert!(!email_domain_allowed(None, &domains));
        assert!(email_domain_allowed(Some("anyone@anywhere.example"), &[]));
    }

    #[test]
    fn slack_human_user_id_rejects_bot_and_malformed_ids() {
        assert!(valid_slack_human_user_id("U12345678"));
        assert!(valid_slack_human_user_id("W123456789A"));
        assert!(!valid_slack_human_user_id("USLACK"));
        assert!(!valid_slack_human_user_id("U1234567"));
        assert!(!valid_slack_human_user_id("u12345678"));
        assert!(!valid_slack_human_user_id("C12345678"));
        assert!(valid_slack_team_id("T12345678"));
        assert!(valid_slack_team_id("E123456789"));
        assert!(!valid_slack_team_id("T1234567"));
        assert!(!valid_slack_team_id("U12345678"));
    }
}
