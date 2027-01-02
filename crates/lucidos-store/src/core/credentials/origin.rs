//! Which credential opens the origin of a source install, and the one row that
//! the access guide keeps for it.

use std::cmp::Reverse;

use super::*;

const GUIDED_TYPE: AuthType = AuthType::Bearer;

fn is_exactly(base_urls: &[String], address: &str) -> bool {
    let [only] = base_urls else {
        return false;
    };
    let parts = |url: &str| {
        let url = reqwest::Url::parse(url.trim()).ok()?;
        Some((url.origin(), url.path().trim_end_matches('/').to_string()))
    };
    parts(only).is_some_and(|scope| parts(address) == Some(scope))
}

/// A service name that says which host the token opens.
fn guided_name(address: &str) -> String {
    let url = reqwest::Url::parse(address).ok();
    let host = url.as_ref().and_then(|url| url.host_str());
    format!("git-{}", host.unwrap_or("origin"))
}

impl CredentialStore {
    /// The credentials that cover `address`, best first: the guide's row while it
    /// is for this address alone, then the newest row for this address alone,
    /// then the order of [`Self::find_by_url`].
    pub async fn for_origin(pool: &PgPool, address: &str) -> Result<Vec<Credential>, sqlx::Error> {
        let guided: Option<Uuid> = sqlx::query_scalar(
            "SELECT credential_id FROM guided_origin_credentials \
             WHERE address = $1 AND credential_id IS NOT NULL",
        )
        .bind(address)
        .fetch_optional(pool)
        .await?;
        let mut found: Vec<_> = Self::sent_by_url(pool)
            .await?
            .into_iter()
            .filter_map(|row| {
                let covered = longest_matching_scope(&row.2, address)?;
                let credential = parse_credential(row);
                let rank = match is_exactly(&credential.base_urls, address) {
                    true if guided == Some(credential.id) => (0, None, 0),
                    true => (1, Some(credential.updated_at), 0),
                    false => (2, None, covered),
                };
                Some((rank, credential))
            })
            .collect();
        found.sort_by_key(|((group, updated, covered), _)| {
            (*group, Reverse(*updated), Reverse(*covered))
        });
        Ok(found
            .into_iter()
            .map(|(_, credential)| credential)
            .collect())
    }

    /// Keep `value` as the guide's credential for `address`, and return its
    /// service name. It replaces the guide's earlier row, and only while that
    /// row is still for this address alone. No other row changes.
    pub async fn save_for_origin(
        pool: &PgPool,
        event_bus: &(impl EventEmitter + ?Sized),
        address: &str,
        value: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<String, sqlx::Error> {
        let mut tx = pool.begin().await?;
        // Two saves for one address take turns on this row.
        sqlx::query(
            "INSERT INTO guided_origin_credentials (address) VALUES ($1) ON CONFLICT DO NOTHING",
        )
        .bind(address)
        .execute(&mut *tx)
        .await?;
        let guided: Option<Uuid> = sqlx::query_scalar(
            "SELECT credential_id FROM guided_origin_credentials WHERE address = $1 FOR UPDATE",
        )
        .bind(address)
        .fetch_one(&mut *tx)
        .await?;
        let replaced: Option<String> = sqlx::query_scalar(
            "UPDATE credentials SET auth_value = $1, updated_at = NOW() \
             WHERE id = $2 AND base_urls = ARRAY[$3] AND auth_type = $4 \
             RETURNING service_name",
        )
        .bind(Secret::<CredentialAuthValue>::new(value))
        .bind(guided)
        .bind(address)
        .bind(GUIDED_TYPE.to_string())
        .fetch_optional(&mut *tx)
        .await?;
        let (service_name, created) = match replaced {
            Some(name) => (name, false),
            None => (Self::add_guided_row(&mut tx, address, value).await?, true),
        };
        tx.commit().await?;
        crate::core::secret_reference::forget_resolved_values();
        let event = if created {
            SystemEvent::CredentialCreated {
                service_name: service_name.clone(),
                auth_type: GUIDED_TYPE,
                actor,
            }
        } else {
            SystemEvent::CredentialUpdated {
                service_name: service_name.clone(),
                actor,
            }
        };
        event_bus
            .emit_or_log(BusEvent::System(event), "[Credentials] save_for_origin")
            .await;
        Ok(service_name)
    }

    async fn add_guided_row(
        conn: &mut sqlx::PgConnection,
        address: &str,
        value: &str,
    ) -> Result<String, sqlx::Error> {
        let plain = guided_name(address);
        let mut name = plain.clone();
        let mut number = 1;
        let id: Uuid = loop {
            let added = sqlx::query_scalar(
                "INSERT INTO credentials (service_name, base_urls, auth_type, auth_value) \
                 SELECT $1, ARRAY[$2], $3, $4 \
                 WHERE NOT EXISTS (SELECT 1 FROM credentials WHERE service_name = $1) \
                 ON CONFLICT DO NOTHING RETURNING id",
            )
            .bind(&name)
            .bind(address)
            .bind(GUIDED_TYPE.to_string())
            .bind(Secret::<CredentialAuthValue>::new(value))
            .fetch_optional(&mut *conn)
            .await?;
            if let Some(id) = added {
                break id;
            }
            number += 1;
            name = format!("{plain}-{number}");
        };
        sqlx::query("UPDATE guided_origin_credentials SET credential_id = $2 WHERE address = $1")
            .bind(address)
            .bind(id)
            .execute(&mut *conn)
            .await?;
        Ok(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{setup_test_db, teardown_test_db, MockEventEmitter};

    const ADDRESS: &str = "https://git.example.org/team/repo.git";

    struct Db {
        pool: PgPool,
        bus: MockEventEmitter,
        name: String,
    }

    impl Db {
        async fn new() -> Self {
            let (pool, name) = setup_test_db().await;
            let bus = MockEventEmitter::with_pool(pool.clone());
            Self { pool, bus, name }
        }

        async fn add(&self, name: &str, auth_type: AuthType, scope: &[&str]) {
            let scope: Vec<String> = scope.iter().map(|url| url.to_string()).collect();
            CredentialStore::upsert(
                &self.pool, &self.bus, name, &scope, auth_type, name, None, None, None,
            )
            .await
            .unwrap();
        }

        async fn save(&self, value: &str) -> String {
            CredentialStore::save_for_origin(&self.pool, &self.bus, ADDRESS, value, None)
                .await
                .unwrap()
        }

        async fn order(&self) -> Vec<String> {
            let found = CredentialStore::for_origin(&self.pool, ADDRESS).await;
            found.unwrap().into_iter().map(|c| c.service_name).collect()
        }

        /// Each row's name, scope and secret.
        async fn rows(&self) -> Vec<(String, Vec<String>, String)> {
            let rows = CredentialStore::list_all_with_secrets(&self.pool).await;
            rows.unwrap()
                .into_iter()
                .map(|c| (c.service_name, c.base_urls, c.stored_value))
                .collect()
        }

        async fn events(&self, event_type: &str) -> i64 {
            sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = $1")
                .bind(event_type)
                .fetch_one(&self.pool)
                .await
                .unwrap()
        }

        async fn drop(self) {
            self.pool.close().await;
            teardown_test_db(&self.name).await;
        }
    }

    #[tokio::test]
    async fn a_save_replaces_only_the_row_the_guide_made() {
        let db = Db::new().await;
        let other = "https://git.example.org/other.git";
        db.add("a-broad", AuthType::Bearer, &["https://git.example.org"])
            .await;
        db.add("a-two", AuthType::Bearer, &[ADDRESS, other]).await;
        db.add("a-secret", AuthType::Secret, &[ADDRESS]).await;
        db.add("a-user", AuthType::Bearer, &[ADDRESS]).await;
        // The guide's own name, taken by the user.
        db.add("git-git.example.org", AuthType::Bearer, &[ADDRESS])
            .await;
        let before = db.rows().await;
        let created = db.events("CredentialCreated").await;

        let name = db.save("first").await;
        assert_eq!(name, "git-git.example.org-2");
        assert_eq!(db.save("second").await, name);
        let after = db.rows().await;
        assert_eq!(after.len(), before.len() + 1);
        for row in &before {
            assert!(after.contains(row), "{row:?} changed");
        }
        let guided = (name.clone(), vec![ADDRESS.to_string()], "second".into());
        assert!(after.contains(&guided));
        assert_eq!(db.events("CredentialCreated").await, created + 1);
        assert_eq!(db.events("CredentialUpdated").await, 1);
        assert_eq!(db.order().await[0], name);

        // The user widens the guide's row, so it is theirs now.
        let id = CredentialStore::id_of(&db.pool, &name, AuthType::Bearer).await;
        let wide = [ADDRESS.to_string(), other.to_string()];
        CredentialStore::set_base_urls(&db.pool, &db.bus, id.unwrap().unwrap(), &wide, None)
            .await
            .unwrap();
        assert_ne!(db.order().await[0], name);
        let third = db.save("third").await;
        assert_eq!(third, "git-git.example.org-3");
        assert_eq!(db.order().await[0], third);
        let widened = (name, wide.to_vec(), "second".to_string());
        assert!(db.rows().await.contains(&widened));
        db.drop().await;
    }

    #[tokio::test]
    async fn a_deleted_guided_row_is_made_again() {
        let db = Db::new().await;
        let name = db.save("first").await;
        let id = CredentialStore::id_of(&db.pool, &name, AuthType::Bearer).await;
        CredentialStore::delete(&db.pool, &db.bus, id.unwrap().unwrap(), None)
            .await
            .unwrap();
        assert_eq!(db.save("second").await, name);
        assert_eq!(db.rows().await.len(), 1);
        db.drop().await;
    }

    #[tokio::test]
    async fn two_saves_at_once_leave_one_row() {
        let db = Db::new().await;
        let (one, two) = tokio::join!(db.save("one"), db.save("two"));
        assert_eq!(one, two);
        assert_eq!(db.rows().await.len(), 1);
        db.drop().await;
    }

    #[tokio::test]
    async fn the_newest_row_for_this_address_alone_comes_before_the_usual_order() {
        let db = Db::new().await;
        let other = "https://git.example.org/other.git";
        db.add("b-host", AuthType::Bearer, &["https://git.example.org"])
            .await;
        db.add("a-host", AuthType::Basic, &["https://git.example.org"])
            .await;
        db.add(
            "c-team",
            AuthType::Bearer,
            &["https://git.example.org/team"],
        )
        .await;
        db.add("0-elsewhere", AuthType::Bearer, &[other]).await;
        db.add("0-secret", AuthType::Secret, &[ADDRESS]).await;
        assert_eq!(db.order().await, ["c-team", "a-host", "b-host"]);
        let usual = CredentialStore::find_by_url(&db.pool, ADDRESS).await;
        assert_eq!(usual.unwrap().unwrap().service_name, "c-team");

        db.add("0-two", AuthType::Bearer, &[ADDRESS, other]).await;
        db.add("a-older", AuthType::Bearer, &[ADDRESS]).await;
        db.add("z-newer", AuthType::Bearer, &[&format!("{ADDRESS}/")])
            .await;
        let order = db.order().await;
        assert_eq!(order[..3], ["z-newer", "a-older", "0-two"]);
        let usual = CredentialStore::find_by_url(&db.pool, ADDRESS).await;
        assert_eq!(usual.unwrap().unwrap().service_name, "0-two");
        db.drop().await;
    }
}
