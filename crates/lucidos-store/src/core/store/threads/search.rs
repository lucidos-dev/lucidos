use super::*;

/// INVARIANT: Single definition for thread-search recency decay and exact-title boost,
/// shared between the SQL candidate cut and the engine ranker.
pub const EXACT_TITLE_BOOST: f64 = 1.25;
pub const RECENCY_FLOOR: f64 = 0.5;
pub const RECENCY_DECAY_DAYS: f64 = 14.0;
pub const TEXT_MATCH_DAMPEN_THRESHOLD: i64 = 100;

/// INVARIANT: A trigram index needs 3 characters to narrow a search. A shorter token
/// would make Postgres recheck every message.
const MIN_INDEXED_TOKEN_CHARS: usize = 3;

fn is_indexable(token: &str) -> bool {
    token.chars().filter(|c| c.is_alphanumeric()).count() >= MIN_INDEXED_TOKEN_CHARS
}

fn contains_pattern(token: &str) -> String {
    format!("%{}%", super::super::escape_like(token))
}

pub(super) fn text_search_sql(with_entities: bool, has_long_tokens: bool) -> String {
    let thread_cols_prefixed = thread_cols("s");
    let min_word_break_pos = FALLBACK_TITLE_MIN_WORD_BREAK + 1;
    let fallback_hard_cut = FALLBACK_TITLE_MAX_CHARS - 1;
    let recency_span = 1.0 - RECENCY_FLOOR;
    let exact_boost =
        format!("CASE WHEN shown.title ILIKE $6 THEN {EXACT_TITLE_BOOST} ELSE 1.0 END");
    let dampen_factor = format!(
        "CASE WHEN NOT (shown.title ILIKE $3) AND s.message_count > {TEXT_MATCH_DAMPEN_THRESHOLD} \
         THEN {TEXT_MATCH_DAMPEN_THRESHOLD}.0 / s.message_count::float8 ELSE 1.0 END"
    );
    let age_days = "GREATEST(EXTRACT(EPOCH FROM (NOW() - s.last_activity)) / 86400.0, 0.0)";
    let recency_factor =
        format!("({RECENCY_FLOOR} + {recency_span} * EXP(-{age_days} / {RECENCY_DECAY_DAYS}))");
    let (entity_cte, entity_arm) = match (with_entities, has_long_tokens) {
        (true, true) => (
            ", entity_long_threads AS (\
                SELECT tm.thread_id \
                FROM memory_entries me \
                JOIN thread_messages tm \
                  ON tm.event_id = CASE WHEN me.source->>'type' = 'event' THEN (me.source->>'id')::uuid END \
                CROSS JOIN unnest($4::text[]) AS t(pattern) \
                WHERE me.source->>'type' = 'event' \
                  AND jsonb_array_to_search_text(me.entities) ILIKE t.pattern \
                GROUP BY tm.thread_id \
                HAVING COUNT(DISTINCT t.pattern) = cardinality($4::text[])\
            ), entity_matches AS (\
                SELECT c.thread_id, 0.7::float8 AS match_score FROM entity_long_threads c \
                WHERE NOT EXISTS (\
                    SELECT 1 FROM unnest($5::text[]) AS s(pattern) \
                    WHERE NOT EXISTS (\
                        SELECT 1 FROM thread_messages tm \
                        JOIN memory_entries me \
                          ON me.source->>'type' = 'event' \
                         AND me.source->>'id' = tm.event_id::text \
                        WHERE tm.thread_id = c.thread_id \
                          AND jsonb_array_to_search_text(me.entities) ILIKE s.pattern\
                    )\
                )\
            )",
            " UNION ALL SELECT thread_id, match_score FROM entity_matches",
        ),
        (true, false) => (
            ", entity_matches AS (\
                SELECT tm.thread_id, 0.7::float8 AS match_score \
                FROM memory_entries me \
                JOIN thread_messages tm \
                  ON tm.event_id = CASE WHEN me.source->>'type' = 'event' THEN (me.source->>'id')::uuid END \
                CROSS JOIN unnest($1::text[]) AS t(pattern) \
                WHERE me.source->>'type' = 'event' \
                  AND jsonb_array_to_search_text(me.entities) ILIKE t.pattern \
                GROUP BY tm.thread_id \
                HAVING COUNT(DISTINCT t.pattern) = cardinality($1::text[])\
            )",
            " UNION ALL SELECT thread_id, match_score FROM entity_matches",
        ),
        (false, _) => ("", ""),
    };

    format!(
        "WITH title_matches AS (\
            SELECT thread_id, 1.0::float8 AS match_score FROM thread_summaries WHERE title ILIKE ALL($1::text[])\
        ), long_token_threads AS (\
            SELECT tm.thread_id \
            FROM thread_messages tm CROSS JOIN unnest($4::text[]) AS t(pattern) \
            WHERE tm.content ILIKE t.pattern \
            GROUP BY tm.thread_id \
            HAVING COUNT(DISTINCT t.pattern) = cardinality($4::text[])\
        ), content_matches AS (\
            SELECT c.thread_id, 0.7::float8 AS match_score FROM long_token_threads c \
            WHERE NOT EXISTS (\
                SELECT 1 FROM unnest($5::text[]) AS t(pattern) \
                WHERE NOT EXISTS (\
                    SELECT 1 FROM thread_messages tm \
                    WHERE tm.thread_id = c.thread_id AND tm.content ILIKE t.pattern\
                )\
            )\
        ){entity_cte}, draft_matches AS (\
            SELECT thread_id, 0.7::float8 AS match_score FROM thread_summaries \
            WHERE compose_text <> '' AND compose_text ILIKE ALL($1::text[])\
        ), scored AS (\
            SELECT thread_id, match_score FROM title_matches \
            UNION ALL \
            SELECT thread_id, match_score FROM content_matches \
            UNION ALL \
            SELECT thread_id, match_score FROM draft_matches\
            {entity_arm}\
        ), best_scores AS (\
            SELECT thread_id, MAX(match_score) AS score FROM scored GROUP BY thread_id\
        ) \
        SELECT {thread_cols_prefixed}, b.score \
        FROM best_scores b \
        JOIN thread_summaries s ON s.thread_id = b.thread_id \
        CROSS JOIN LATERAL (\
            SELECT CASE \
                WHEN s.title IS NOT NULL THEN btrim(regexp_replace(s.title, '[\\s\\u00A0]+', ' ', 'g')) \
                WHEN char_length(f.norm) <= {FALLBACK_TITLE_MAX_CHARS} THEN f.norm \
                WHEN position(' ' IN substr(LEFT(f.norm, {FALLBACK_TITLE_MAX_CHARS}), {min_word_break_pos})) > 0 \
                    THEN regexp_replace(LEFT(f.norm, {FALLBACK_TITLE_MAX_CHARS}), ' [^ ]*$', '') || '…' \
                ELSE LEFT(f.norm, {fallback_hard_cut}) || '…' \
            END AS title \
            FROM (SELECT btrim(regexp_replace(COALESCE(s.first_message, ''), '[\\s\\u00A0]+', ' ', 'g')) AS norm) f\
        ) shown \
        ORDER BY (shown.title ~* $7) DESC, (shown.title ILIKE $3) DESC, \
                 (b.score * {dampen_factor} * {exact_boost} * {recency_factor}) DESC, \
                 s.last_activity DESC LIMIT $2",
    )
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct MessageMatch {
    pub event_id: uuid::Uuid,
    pub thread_id: uuid::Uuid,
    pub created: chrono::DateTime<chrono::Utc>,
    pub text: String,
}

impl EventStore {
    pub async fn search_threads_by_text(
        &self,
        query: &str,
        limit: i64,
    ) -> Result<Vec<ThreadSearchResult>, Box<dyn std::error::Error + Send + Sync>> {
        let tokens: Vec<&str> = query.split_whitespace().collect();
        if tokens.is_empty() {
            return Ok(vec![]);
        }
        // INVARIANT: Each arm counts DISTINCT patterns against the token count, so a
        // repeated token would make that count unreachable.
        let mut distinct: Vec<&str> = Vec::with_capacity(tokens.len());
        for token in &tokens {
            if !distinct.contains(token) {
                distinct.push(token);
            }
        }
        let patterns: Vec<String> = distinct.iter().map(|t| contains_pattern(t)).collect();
        let (long, short): (Vec<&str>, Vec<&str>) = distinct.iter().partition(|t| is_indexable(t));
        let long_patterns: Vec<String> = long.iter().map(|t| contains_pattern(t)).collect();
        let short_patterns: Vec<String> = short.iter().map(|t| contains_pattern(t)).collect();
        let exact_raw = tokens.join(" ");
        let exact_pattern = super::super::escape_like(&exact_raw);
        let phrase_pattern = format!("%{exact_pattern}%");
        let word_start_regex = format!(r"(^|[^[:alnum:]]){}", regex::escape(&exact_raw));

        #[derive(sqlx::FromRow)]
        struct SearchRow {
            #[sqlx(flatten)]
            row: ThreadRow,
            score: f64,
        }

        let has_memory_entries = crate::core::store::memory_table_exists(&self.pool).await?;
        let rows = sqlx::query_as::<_, SearchRow>(&text_search_sql(
            has_memory_entries,
            !long_patterns.is_empty(),
        ))
        .bind(&patterns)
        .bind(limit)
        .bind(&phrase_pattern)
        .bind(&long_patterns)
        .bind(&short_patterns)
        .bind(&exact_pattern)
        .bind(&word_start_regex)
        .fetch_all(&self.pool)
        .await?;

        if rows.is_empty() {
            return Ok(Vec::new());
        }
        // SQL uses the legacy display title only for ranking. The returned
        // row still contains the full source, which must be masked first.
        let secrets = crate::core::credentials::stored_oauth_values(&self.pool).await?;
        rows.into_iter()
            .map(|mut r| {
                r.row.mask_titles(&secrets)?;
                Ok(ThreadSearchResult {
                    info: row_to_thread_summary(r.row)?,
                    score: r.score,
                })
            })
            .collect()
    }

    pub async fn search_message_events(
        &self,
        query: &str,
        limit: i64,
    ) -> Result<Vec<MessageMatch>, Box<dyn std::error::Error + Send + Sync>> {
        let mut distinct: Vec<&str> = Vec::new();
        for token in query.split_whitespace() {
            if !distinct.contains(&token) {
                distinct.push(token);
            }
        }
        let (long, short): (Vec<&str>, Vec<&str>) = distinct.iter().partition(|t| is_indexable(t));
        if long.is_empty() {
            return Err(format!(
                "search needs a word of {MIN_INDEXED_TOKEN_CHARS} or more letters"
            )
            .into());
        }
        let long_patterns: Vec<String> = long.iter().map(|t| contains_pattern(t)).collect();
        let short_patterns: Vec<String> = short.iter().map(|t| contains_pattern(t)).collect();
        let sql = "SELECT tm.event_id, tm.thread_id, tm.created, tm.content AS text \
             FROM thread_messages tm CROSS JOIN unnest($1::text[]) AS t(pattern) \
             WHERE tm.content ILIKE t.pattern \
               AND NOT EXISTS (SELECT 1 FROM unnest($3::text[]) AS s(pattern) \
                               WHERE tm.content NOT ILIKE s.pattern) \
             GROUP BY tm.event_id \
             HAVING COUNT(DISTINCT t.pattern) = cardinality($1::text[]) \
             ORDER BY tm.created DESC LIMIT $2";
        Ok(sqlx::query_as::<_, MessageMatch>(sql)
            .bind(&long_patterns)
            .bind(limit)
            .bind(&short_patterns)
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn search_threads_by_memory(
        &self,
        scored_event_ids: &[(uuid::Uuid, f64)],
        limit: i64,
    ) -> Result<Vec<ThreadSearchResult>, Box<dyn std::error::Error + Send + Sync>> {
        if scored_event_ids.is_empty() {
            return Ok(vec![]);
        }

        let event_ids: Vec<uuid::Uuid> = scored_event_ids.iter().map(|(id, _)| *id).collect();

        let mut event_scores: std::collections::HashMap<uuid::Uuid, f64> =
            std::collections::HashMap::new();
        for (id, score) in scored_event_ids {
            let entry = event_scores.entry(*id).or_insert(0.0);
            if *score > *entry {
                *entry = *score;
            }
        }

        let thread_event_rows = sqlx::query_as::<_, (String, uuid::Uuid)>(
            r#"
            SELECT DISTINCT thread_id::text, id
            FROM events
            WHERE id = ANY($1::uuid[])
              AND thread_id IS NOT NULL
            "#,
        )
        .bind(&event_ids)
        .fetch_all(&self.pool)
        .await?;

        let mut thread_scores: std::collections::HashMap<String, f64> =
            std::collections::HashMap::new();
        for (thread_id, event_id) in &thread_event_rows {
            if let Some(&score) = event_scores.get(event_id) {
                let entry = thread_scores.entry(thread_id.clone()).or_insert(0.0);
                if score > *entry {
                    *entry = score;
                }
            }
        }

        let thread_uuids: Vec<uuid::Uuid> = thread_scores
            .keys()
            .filter_map(|id| uuid::Uuid::parse_str(id).ok())
            .collect();

        // INVARIANT: No SQL LIMIT: the cut belongs after the score sort below. An
        // unordered `LIMIT` here returns an arbitrary slice of the candidates,
        // so the best-scoring thread is dropped whenever Postgres did not
        // happen to return it. `thread_uuids` is already bounded by the
        // caller's SEMANTIC_CANDIDATE_LIMIT.
        let sql = format!(
            "SELECT {} FROM thread_summaries t WHERE t.thread_id = ANY($1::uuid[])",
            THREAD_COLS.as_str(),
        );
        let rows = sqlx::query_as::<_, ThreadRow>(&sql)
            .bind(&thread_uuids)
            .fetch_all(&self.pool)
            .await?;

        let infos = self.rows_to_thread_summaries(rows).await?;
        let mut results: Vec<ThreadSearchResult> = infos
            .into_iter()
            .map(|info| {
                let score = thread_scores.get(&info.thread_id).copied().unwrap_or(0.5);
                ThreadSearchResult { info, score }
            })
            .collect();
        results.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        results.truncate(limit.max(0) as usize);
        Ok(results)
    }
}
