use super::*;
use anyhow::Result;

impl Store {
    pub async fn search_messages(
        &self,
        query: &str,
        limit: i64,
        options: SearchOptions<'_>,
    ) -> Result<Vec<SearchRow>> {
        let compiled = search_query::compile(query);
        if limit <= 0 || compiled.exact.is_empty() {
            return Ok(Vec::new());
        }

        if compiled.cjk {
            if compiled.trigram_route_ok() {
                match self.search_trigram(&compiled.trigram, limit, options).await {
                    // An empty page at offset > 0 means the trigram route is
                    // exhausted; swapping to LIKE there would change ordering
                    // and surface rows the earlier pages never showed.
                    Ok(rows) if !rows.is_empty() || options.offset > 0 => return Ok(rows),
                    Ok(_) => {}
                    Err(err) => log::warn!("trigram 搜索失败，回退 LIKE: {err:#}"),
                }
            }
            return self.search_like(&compiled.units, limit, options).await;
        }

        match self.search_fts(&compiled.exact, limit, options).await {
            // An empty page at offset > 0 means the exact route is exhausted;
            // relaxing to trigram or any-term OR at the same offset would
            // surface rows the earlier pages never showed.
            Ok(rows) if !rows.is_empty() || options.offset > 0 => return Ok(rows),
            Ok(_) => {}
            Err(err) => {
                log::warn!("FTS 搜索失败，回退 LIKE: {err:#}");
                return self.search_like(&compiled.units, limit, options).await;
            }
        }
        if compiled.trigram_eligible() {
            match self.search_trigram(&compiled.trigram, limit, options).await {
                Ok(rows) if !rows.is_empty() || options.offset > 0 => return Ok(rows),
                Ok(_) => {}
                Err(err) => log::warn!("trigram 搜索失败: {err:#}"),
            }
        }
        if let Some(any_term) = compiled.any_term.as_deref() {
            match self.search_fts(any_term, limit, options).await {
                Ok(rows) if !rows.is_empty() || options.offset > 0 => return Ok(rows),
                Ok(_) => {}
                Err(err) => log::warn!("逐词 OR 搜索失败: {err:#}"),
            }
        }
        Ok(Vec::new())
    }

    /// The message immediately before and after each hit, keyed by hit message
    /// id, in one query: a page of hits never costs a query per hit.
    pub async fn load_search_neighbors(
        &self,
        anchors: &[String],
    ) -> Result<std::collections::HashMap<String, SearchNeighbors>> {
        #[derive(sqlx::FromRow)]
        struct NeighborRow {
            side: String,
            anchor_id: String,
            id: String,
            role: String,
            content: String,
            content_truncated: i64,
            name: Option<String>,
            tool_calls: Option<String>,
            tool_calls_truncated: i64,
        }

        let mut neighbors = std::collections::HashMap::with_capacity(anchors.len());
        if anchors.is_empty() {
            return Ok(neighbors);
        }
        let placeholders = std::iter::repeat_n("(?)", anchors.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "WITH anchors(id) AS (VALUES {placeholders}),
             prev AS (
                 SELECT a.id AS anchor_id, p.id AS id, p.role AS role,
                        substr(p.content, 1, 1200) AS content,
                        length(p.content) > 1200 AS content_truncated,
                        p.name AS name,
                        CASE WHEN p.tool_calls IS NULL THEN NULL
                             ELSE substr(p.tool_calls, 1, 200) END AS tool_calls,
                        CASE WHEN p.tool_calls IS NULL THEN 0
                             ELSE length(p.tool_calls) > 200 END AS tool_calls_truncated
                 FROM anchors
                 JOIN messages a ON a.id = anchors.id
                 JOIN messages p ON p.rowid = (
                     SELECT q.rowid FROM messages q
                     WHERE q.session_id = a.session_id AND q.seq < a.seq
                     ORDER BY q.seq DESC LIMIT 1)
             ),
             nxt AS (
                 SELECT a.id AS anchor_id, n.id AS id, n.role AS role,
                        substr(n.content, 1, 1200) AS content,
                        length(n.content) > 1200 AS content_truncated,
                        n.name AS name,
                        CASE WHEN n.tool_calls IS NULL THEN NULL
                             ELSE substr(n.tool_calls, 1, 200) END AS tool_calls,
                        CASE WHEN n.tool_calls IS NULL THEN 0
                             ELSE length(n.tool_calls) > 200 END AS tool_calls_truncated
                 FROM anchors
                 JOIN messages a ON a.id = anchors.id
                 JOIN messages n ON n.rowid = (
                     SELECT q.rowid FROM messages q
                     WHERE q.session_id = a.session_id AND q.seq > a.seq
                     ORDER BY q.seq ASC LIMIT 1)
             )
             SELECT 'before' AS side, anchor_id, id, role, content,
                    content_truncated, name, tool_calls, tool_calls_truncated FROM prev
             UNION ALL
             SELECT 'after' AS side, anchor_id, id, role, content,
                    content_truncated, name, tool_calls, tool_calls_truncated FROM nxt"
        );
        let mut query = sqlx::query_as::<_, NeighborRow>(sqlx::AssertSqlSafe(sql.as_str()));
        for anchor in anchors {
            query = query.bind(anchor);
        }
        for row in query.fetch_all(&self.pool).await? {
            let entry: &mut SearchNeighbors = neighbors.entry(row.anchor_id).or_default();
            let preview = MessagePreview {
                id: row.id,
                role: row.role,
                content: row.content,
                content_truncated: row.content_truncated != 0,
                name: row.name,
                tool_calls: row.tool_calls,
                tool_calls_truncated: row.tool_calls_truncated != 0,
            };
            match row.side.as_str() {
                "before" => entry.before = Some(preview),
                _ => entry.after = Some(preview),
            }
        }
        Ok(neighbors)
    }

    pub(super) async fn search_fts(
        &self,
        expression: &str,
        limit: i64,
        options: SearchOptions<'_>,
    ) -> Result<Vec<SearchRow>> {
        self.search_index("messages_fts", expression, limit, options)
            .await
    }

    pub(super) async fn search_trigram(
        &self,
        expression: &str,
        limit: i64,
        options: SearchOptions<'_>,
    ) -> Result<Vec<SearchRow>> {
        self.search_index("messages_fts_trigram", expression, limit, options)
            .await
    }

    /// One FTS5 index read; only the index name (and therefore its `rank`
    /// column) differs between the word index and the trigram index.
    pub(super) async fn search_index(
        &self,
        index: &str,
        expression: &str,
        limit: i64,
        options: SearchOptions<'_>,
    ) -> Result<Vec<SearchRow>> {
        let order = match options.sort {
            SearchSort::Relevance => format!("{index}.rank"),
            SearchSort::Newest => format!("m.created_at DESC, m.seq DESC, {index}.rank"),
            SearchSort::Oldest => format!("m.created_at ASC, m.seq ASC, {index}.rank"),
        };
        let sql = format!(
            "SELECT m.session_id, s.title, m.id AS message_id, m.role,
                    substr(m.content, 1, 4001) AS content,
                    length(m.content) AS content_total_chars,
                    snippet({index}, 0, '[', ']', ' … ', 12) AS snippet,
                    m.seq, m.created_at
             FROM {index}
             JOIN messages m ON m.rowid = {index}.rowid
             JOIN sessions s ON s.id = m.session_id
             WHERE {index} MATCH ? AND s.kind NOT IN ('subagent', 'cron') AND m.is_preset = 0
               AND (? IS NULL OR s.channel = ?)
               AND (? IS NULL OR m.session_id = ?)
             ORDER BY {order}
             LIMIT ? OFFSET ?"
        );
        let rows = sqlx::query_as::<_, SearchRow>(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(expression)
            .bind(options.channel)
            .bind(options.channel)
            .bind(options.session_id)
            .bind(options.session_id)
            .bind(limit)
            .bind(options.offset.max(0))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    pub(super) async fn search_like(
        &self,
        terms: &[String],
        limit: i64,
        options: SearchOptions<'_>,
    ) -> Result<Vec<SearchRow>> {
        let Some(first) = terms.first() else {
            return Ok(Vec::new());
        };
        let order = match options.sort {
            SearchSort::Oldest => "m.created_at ASC, m.seq ASC",
            _ => "m.created_at DESC, m.seq DESC",
        };
        let mut sql = String::from(
            "SELECT m.session_id, s.title, m.id AS message_id, m.role,
                    substr(m.content, 1, 4001) AS content,
                    length(m.content) AS content_total_chars,
                    substr(m.content, max(1, instr(m.content, ?) - 40), 120) AS snippet,
                    m.seq, m.created_at
             FROM messages m
             JOIN sessions s ON s.id = m.session_id
             WHERE s.kind NOT IN ('subagent', 'cron') AND m.is_preset = 0
               AND (? IS NULL OR s.channel = ?)
               AND (? IS NULL OR m.session_id = ?) AND (",
        );
        for (index, _) in terms.iter().enumerate() {
            if index > 0 {
                sql.push_str(" OR ");
            }
            sql.push_str("m.content LIKE ? ESCAPE '\\'");
        }
        sql.push_str(&format!(") ORDER BY {order} LIMIT ? OFFSET ?"));

        // 动态部分只有 LIKE 占位符的数量；查询词全部走 bind，不拼接用户输入。
        let mut statement = sqlx::query_as::<_, SearchRow>(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(first.as_str())
            .bind(options.channel)
            .bind(options.channel)
            .bind(options.session_id)
            .bind(options.session_id);
        for term in terms {
            statement = statement.bind(like_pattern(term));
        }
        let rows = statement
            .bind(limit)
            .bind(options.offset.max(0))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }
}

fn like_pattern(term: &str) -> String {
    let mut pattern = String::with_capacity(term.len() + 2);
    pattern.push('%');
    for ch in term.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    pattern
}
