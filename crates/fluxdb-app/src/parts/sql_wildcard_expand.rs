use std::ops::{ControlFlow, Range};

use sqlparser::ast::{
    Select, SelectItem, SelectItemQualifiedWildcardKind, TableFactor,
    Visit, Visitor, WildcardAdditionalOptions,
};
use sqlparser::parser::Parser;

/// 展开 `SELECT *` 的结果。`range` 为原 SQL 中被替换的字节区间，
/// 包含限定符（如 `u.*` 的 `u.*`）与通配符本身。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExpandSelectWildcardResult {
    NotOnWildcard,
    Unsupported,
    NoColumns,
    Cancelled,
    Expanded {
        range: Range<usize>,
        replacement: String,
    },
}

struct WildcardTable {
    name_parts: Vec<String>,
    /// 未限定通配符且 FROM 有多表时，每列前加上的 `alias.` / `table.`。
    prefix: Option<String>,
}

struct WildcardSite {
    replace: Range<usize>,
    tables: Vec<WildcardTable>,
    /// 限定通配符（`u.*`）原样保留限定符，所有列共用。
    qualified_prefix: Option<String>,
}

enum WildcardLookup {
    NotOnWildcard,
    Unsupported,
    Found(WildcardSite),
}

impl AppController {
    /// 解析光标所在通配符并读取表列元数据，返回替换区间与显式列清单。
    ///
    /// `cursor` 为 SQL 字节偏移；光标可停在 `*` 上或其紧后方。元数据复用
    /// `load_hover_columns` 的缓存与取消语义；取消或文本已变化时返回
    /// `Cancelled`，由 UI 丢弃过期结果。
    pub fn expand_select_wildcard(
        &self,
        connection_id: ConnectionId,
        database: Option<&str>,
        schema: Option<&str>,
        sql: &str,
        cursor: usize,
        should_cancel: &dyn Fn() -> bool,
    ) -> fluxdb_core::Result<ExpandSelectWildcardResult> {
        if should_cancel() {
            return Ok(ExpandSelectWildcardResult::Cancelled);
        }
        let Some(config) = self.connection_config(connection_id) else {
            return Err(Error::new(ErrorKind::Connection, "连接不存在"));
        };
        let kind = config.kind;
        let site = match locate_select_wildcard(sql, cursor, kind) {
            WildcardLookup::NotOnWildcard => return Ok(ExpandSelectWildcardResult::NotOnWildcard),
            WildcardLookup::Unsupported => return Ok(ExpandSelectWildcardResult::Unsupported),
            WildcardLookup::Found(site) => site,
        };
        let mut columns_per_table = Vec::with_capacity(site.tables.len());
        for table in &site.tables {
            if should_cancel() {
                return Ok(ExpandSelectWildcardResult::Cancelled);
            }
            let Some(path) =
                table_object_path(connection_id, database, schema, kind, &table.name_parts)
            else {
                return Ok(ExpandSelectWildcardResult::Unsupported);
            };
            let table_columns = self.load_hover_columns(&path, should_cancel)?;
            if should_cancel() {
                return Ok(ExpandSelectWildcardResult::Cancelled);
            }
            let names = table_columns
                .into_iter()
                .map(|column| column.name)
                .collect::<Vec<_>>();
            if names.is_empty() {
                return Ok(ExpandSelectWildcardResult::NoColumns);
            }
            columns_per_table.push(names);
        }
        let Some(replacement) = render_wildcard_replacement(&site, &columns_per_table, kind) else {
            return Ok(ExpandSelectWildcardResult::NoColumns);
        };
        Ok(ExpandSelectWildcardResult::Expanded {
            range: site.replace,
            replacement,
        })
    }
}

fn table_object_path(
    connection_id: ConnectionId,
    database: Option<&str>,
    schema: Option<&str>,
    kind: DatabaseKind,
    parts: &[String],
) -> Option<ObjectPath> {
    let (database, schema, name) = match parts {
        [name] => (
            database.map(str::to_string),
            schema.map(str::to_string),
            name.clone(),
        ),
        [first, name] => match kind {
            DatabaseKind::MySql
            | DatabaseKind::TiDb
            | DatabaseKind::MariaDb
            | DatabaseKind::ClickHouse => (Some(first.clone()), None, name.clone()),
            _ => (
                database.map(str::to_string),
                Some(first.clone()),
                name.clone(),
            ),
        },
        [.., db, sch, name] => (Some(db.clone()), Some(sch.clone()), name.clone()),
        [] => return None,
    };
    Some(ObjectPath {
        connection_id,
        database,
        schema,
        name,
        kind: ObjectKind::Table,
    })
}

fn render_wildcard_replacement(
    site: &WildcardSite,
    columns_per_table: &[Vec<String>],
    kind: DatabaseKind,
) -> Option<String> {
    if columns_per_table.len() != site.tables.len() {
        return None;
    }
    let dialect = fluxdb_core::sql_dialect(kind);
    let mut rendered = Vec::new();
    for (table, columns) in site.tables.iter().zip(columns_per_table) {
        let prefix = site
            .qualified_prefix
            .as_deref()
            .or(table.prefix.as_deref())
            .unwrap_or("");
        for column in columns {
            rendered.push(format!("{prefix}{}", dialect.quote_identifier(column)));
        }
    }
    (!rendered.is_empty()).then(|| rendered.join(", "))
}

fn locate_select_wildcard(sql: &str, cursor: usize, kind: DatabaseKind) -> WildcardLookup {
    if !cursor_touches_star(sql, cursor) {
        return WildcardLookup::NotOnWildcard;
    }
    let Some(dialect) = policy_for(kind).map(|policy| policy.parser_dialect()) else {
        return WildcardLookup::Unsupported;
    };
    let statement_range = match sql_statement_byte_ranges(sql, kind) {
        Some(ranges) => ranges
            .into_iter()
            .find(|range| cursor >= range.start && cursor <= range.end),
        None => (cursor <= sql.len()).then_some(0..sql.len()),
    };
    let Some(statement_range) = statement_range else {
        return WildcardLookup::NotOnWildcard;
    };
    let statement = &sql[statement_range.clone()];
    let Ok(statements) = Parser::parse_sql(dialect, statement) else {
        return WildcardLookup::Unsupported;
    };
    if statements.len() != 1 {
        return WildcardLookup::Unsupported;
    }
    let mut finder = WildcardFinder {
        statement,
        line_starts: wildcard_line_starts(statement),
        cursor: cursor - statement_range.start,
        cte_names: BTreeSet::new(),
        outcome: None,
    };
    let _ = statements[0].visit(&mut finder);
    match finder.outcome {
        Some(WildcardLookup::Found(mut site)) => {
            site.replace = (statement_range.start + site.replace.start)
                ..(statement_range.start + site.replace.end);
            WildcardLookup::Found(site)
        }
        Some(other) => other,
        None => WildcardLookup::Unsupported,
    }
}

fn cursor_touches_star(sql: &str, cursor: usize) -> bool {
    let bytes = sql.as_bytes();
    bytes.get(cursor) == Some(&b'*') || cursor > 0 && bytes.get(cursor - 1) == Some(&b'*')
}

struct WildcardFinder<'a> {
    statement: &'a str,
    line_starts: Vec<usize>,
    cursor: usize,
    cte_names: BTreeSet<String>,
    outcome: Option<WildcardLookup>,
}

impl Visitor for WildcardFinder<'_> {
    type Break = ();

    fn pre_visit_query(&mut self, query: &sqlparser::ast::Query) -> ControlFlow<()> {
        if let Some(with) = &query.with {
            for cte in &with.cte_tables {
                self.cte_names
                    .insert(cte.alias.name.value.to_ascii_lowercase());
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_select(&mut self, select: &Select) -> ControlFlow<()> {
        for item in &select.projection {
            let (options, qualified) = match item {
                SelectItem::Wildcard(options) => (options, None),
                SelectItem::QualifiedWildcard(
                    SelectItemQualifiedWildcardKind::ObjectName(name),
                    options,
                ) => (options, Some(name)),
                _ => continue,
            };
            let Some((star_start, star_end)) = self.wildcard_span(options) else {
                continue;
            };
            if self.cursor != star_start && self.cursor != star_end {
                continue;
            }
            if options.opt_ilike.is_some()
                || options.opt_exclude.is_some()
                || options.opt_except.is_some()
                || options.opt_replace.is_some()
                || options.opt_rename.is_some()
                || options.opt_alias.is_some()
            {
                self.outcome = Some(WildcardLookup::Unsupported);
                return ControlFlow::Break(());
            }
            let site = match qualified {
                Some(name) => self.qualified_site(name, star_end, select),
                None => self.unqualified_site(star_start, star_end, select),
            };
            self.outcome = Some(match site {
                Some(site) => WildcardLookup::Found(site),
                None => WildcardLookup::Unsupported,
            });
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    }
}

impl WildcardFinder<'_> {
    fn wildcard_span(&self, options: &WildcardAdditionalOptions) -> Option<(usize, usize)> {
        let span = options.wildcard_token.0.span;
        let start = loc_to_offset(
            &self.line_starts,
            self.statement,
            span.start.line,
            span.start.column,
        )?;
        let end = loc_to_offset(
            &self.line_starts,
            self.statement,
            span.end.line,
            span.end.column,
        )?;
        (self.statement.get(start..end) == Some("*")).then_some((start, end))
    }

    fn qualified_site(
        &self,
        name: &ObjectName,
        star_end: usize,
        select: &Select,
    ) -> Option<WildcardSite> {
        let idents = object_name_idents(name)?;
        let first = idents.first()?;
        let last = idents.last()?;
        let qual_start = self.ident_start(first)?;
        let qual_end = self.ident_end(last)?;
        for factor in from_factors(select) {
            let TableFactor::Table {
                name,
                alias: factor_alias,
                args,
                ..
            } = factor
            else {
                continue;
            };
            if args.is_some() {
                continue;
            }
            let matched = match factor_alias {
                Some(alias) => alias.name.value.eq_ignore_ascii_case(&last.value),
                None => {
                    let parts = object_name_parts(name)?;
                    if idents.len() > 1 {
                        parts.len() == idents.len()
                            && parts
                                .iter()
                                .zip(&idents)
                                .all(|(part, ident)| part.eq_ignore_ascii_case(&ident.value))
                    } else {
                        parts
                            .last()
                            .is_some_and(|part| part.eq_ignore_ascii_case(&last.value))
                    }
                }
            };
            if !matched {
                continue;
            }
            let parts = object_name_parts(name)?;
            if is_cte(&parts, &self.cte_names) {
                return None;
            }
            let qualifier = self.statement.get(qual_start..qual_end)?;
            return Some(WildcardSite {
                replace: qual_start..star_end,
                tables: vec![WildcardTable {
                    name_parts: parts,
                    prefix: None,
                }],
                qualified_prefix: Some(format!("{qualifier}.")),
            });
        }
        None
    }

    fn unqualified_site(
        &self,
        star_start: usize,
        star_end: usize,
        select: &Select,
    ) -> Option<WildcardSite> {
        let mut tables = Vec::new();
        for factor in from_factors(select) {
            let TableFactor::Table {
                name, alias, args, ..
            } = factor
            else {
                return None;
            };
            if args.is_some() {
                return None;
            }
            let parts = object_name_parts(name)?;
            if is_cte(&parts, &self.cte_names) {
                return None;
            }
            let qualifier = match alias {
                Some(alias) => self.ident_source(&alias.name)?,
                None => {
                    let last = name.0.last()?.as_ident()?;
                    self.ident_source(last)?
                }
            };
            tables.push(WildcardTable {
                name_parts: parts,
                prefix: Some(format!("{qualifier}.")),
            });
        }
        if tables.is_empty() {
            return None;
        }
        // 单表无需限定；多表必须加前缀，否则展开后列名来源不清且可能歧义。
        if tables.len() == 1
            && let Some(table) = tables.first_mut()
        {
            table.prefix = None;
        }
        Some(WildcardSite {
            replace: star_start..star_end,
            tables,
            qualified_prefix: None,
        })
    }

    fn ident_start(&self, ident: &sqlparser::ast::Ident) -> Option<usize> {
        loc_to_offset(
            &self.line_starts,
            self.statement,
            ident.span.start.line,
            ident.span.start.column,
        )
    }

    fn ident_end(&self, ident: &sqlparser::ast::Ident) -> Option<usize> {
        loc_to_offset(
            &self.line_starts,
            self.statement,
            ident.span.end.line,
            ident.span.end.column,
        )
    }

    fn ident_source(&self, ident: &sqlparser::ast::Ident) -> Option<&str> {
        self.statement
            .get(self.ident_start(ident)?..self.ident_end(ident)?)
    }
}

fn from_factors(select: &Select) -> impl Iterator<Item = &TableFactor> {
    select.from.iter().flat_map(|table| {
        std::iter::once(&table.relation).chain(table.joins.iter().map(|join| &join.relation))
    })
}

fn object_name_idents(name: &ObjectName) -> Option<Vec<&sqlparser::ast::Ident>> {
    name.0.iter().map(|part| part.as_ident()).collect()
}

fn object_name_parts(name: &ObjectName) -> Option<Vec<String>> {
    object_name_idents(name)
        .map(|idents| idents.into_iter().map(|ident| ident.value.clone()).collect())
}

fn is_cte(parts: &[String], cte_names: &BTreeSet<String>) -> bool {
    parts.len() == 1
        && parts
            .first()
            .is_some_and(|name| cte_names.contains(&name.to_ascii_lowercase()))
}

fn wildcard_line_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0];
    starts.extend(source.match_indices('\n').map(|(index, _)| index + 1));
    starts
}

/// 把 sqlparser 的 1-based (行, 列) 转成 UTF-8 字节偏移；列按字符计数。
fn loc_to_offset(line_starts: &[usize], source: &str, line: u64, column: u64) -> Option<usize> {
    let line_index = usize::try_from(line.checked_sub(1)?).ok()?;
    let line_start = *line_starts.get(line_index)?;
    let line_end = source[line_start..]
        .find('\n')
        .map_or(source.len(), |offset| line_start + offset);
    let mut remaining = usize::try_from(column.checked_sub(1)?).ok()?;
    let line_text = source.get(line_start..line_end)?;
    for (index, _) in line_text.char_indices() {
        if remaining == 0 {
            return Some(line_start + index);
        }
        remaining -= 1;
    }
    (remaining == 0).then_some(line_end)
}

#[cfg(test)]
mod sql_wildcard_expand_tests {
    use super::*;

    fn expand_with(sql: &str, cursor: usize, columns: &[&[&str]]) -> Option<(Range<usize>, String)> {
        let WildcardLookup::Found(site) = locate_select_wildcard(sql, cursor, DatabaseKind::Postgres)
        else {
            return None;
        };
        let columns = columns
            .iter()
            .map(|names| names.iter().map(|name| (*name).to_string()).collect())
            .collect::<Vec<Vec<String>>>();
        let replacement = render_wildcard_replacement(&site, &columns, DatabaseKind::Postgres)?;
        Some((site.replace, replacement))
    }

    #[test]
    fn expands_unqualified_single_table() {
        let sql = "SELECT * FROM users";
        let cursor = sql.find('*').expect("star");
        let (range, replacement) =
            expand_with(sql, cursor, &[&["id", "name"]]).expect("expansion");
        assert_eq!(range, 7..8);
        assert_eq!(replacement, "\"id\", \"name\"");
        assert_eq!(
            format!("{}{}{}", &sql[..range.start], replacement, &sql[range.end..]),
            "SELECT \"id\", \"name\" FROM users"
        );
    }

    #[test]
    fn expands_cursor_after_star() {
        let sql = "SELECT * FROM users";
        let cursor = sql.find('*').expect("star") + 1;
        let (range, _) = expand_with(sql, cursor, &[&["id"]]).expect("expansion");
        assert_eq!(range, 7..8);
    }

    #[test]
    fn qualified_star_keeps_qualifier_and_replaces_it() {
        let sql = "SELECT u.* FROM users u";
        let cursor = sql.find('*').expect("star");
        let (range, replacement) =
            expand_with(sql, cursor, &[&["id", "name"]]).expect("expansion");
        assert_eq!(&sql[range.clone()], "u.*");
        assert_eq!(replacement, "u.\"id\", u.\"name\"");
    }

    #[test]
    fn unqualified_star_with_join_prefixes_each_table() {
        let sql = "SELECT * FROM users u JOIN orders o ON o.user_id = u.id";
        let cursor = sql.find('*').expect("star");
        let (_, replacement) = expand_with(
            sql,
            cursor,
            &[&["id", "name"], &["id", "user_id"]],
        )
        .expect("expansion");
        assert_eq!(
            replacement,
            "u.\"id\", u.\"name\", o.\"id\", o.\"user_id\""
        );
    }

    #[test]
    fn schema_qualified_table_uses_last_part_for_default_qualifier() {
        let sql = "SELECT * FROM public.users";
        let cursor = sql.find('*').expect("star");
        let (_, replacement) = expand_with(sql, cursor, &[&["id"]]).expect("expansion");
        assert_eq!(replacement, "\"id\"");
    }

    #[test]
    fn multiline_statement_maps_span_to_byte_offset() {
        let sql = "SELECT\n  *\nFROM users";
        let cursor = sql.find('*').expect("star");
        let (range, replacement) = expand_with(sql, cursor, &[&["id"]]).expect("expansion");
        assert_eq!(range, cursor..cursor + 1);
        assert_eq!(replacement, "\"id\"");
    }

    #[test]
    fn cursor_off_star_is_not_on_wildcard() {
        let sql = "SELECT * FROM users";
        assert!(matches!(
            locate_select_wildcard(sql, 0, DatabaseKind::Postgres),
            WildcardLookup::NotOnWildcard
        ));
    }

    #[test]
    fn cte_source_is_unsupported() {
        let sql = "WITH c AS (SELECT * FROM users) SELECT * FROM c";
        let cursor = sql.rfind('*').expect("star");
        assert!(matches!(
            locate_select_wildcard(sql, cursor, DatabaseKind::Postgres),
            WildcardLookup::Unsupported
        ));
    }

    #[test]
    fn selects_matching_statement_when_multiple_statements_exist() {
        let sql = "SELECT 1;\nSELECT * FROM users;";
        let cursor = sql.rfind('*').expect("star");
        let (range, replacement) = expand_with(sql, cursor, &[&["id"]]).expect("expansion");
        assert_eq!(&sql[range], "*");
        assert_eq!(replacement, "\"id\"");
    }
}
