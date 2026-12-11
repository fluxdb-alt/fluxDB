fn data_filter_rule_sql(rule: &DataFilterRule, db_kind: DatabaseKind) -> Option<String> {
    if !rule.enabled {
        return None;
    }
    let field = sql_quote_ident(rule.field.as_deref()?, db_kind);
    let normalized_values = rule
        .values
        .iter()
        .map(|value| normalized_data_filter_value(value))
        .collect::<Vec<_>>();
    let values = normalized_values
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let first_value = values.first().copied().unwrap_or("?");
    let first = sql_quote_literal(first_value);

    let sql = match rule.operator {
        DataFilterOperator::Eq => data_filter_multi_value_sql(&field, " = ", " OR ", &values),
        DataFilterOperator::Ne => data_filter_multi_value_sql(&field, " != ", " AND ", &values),
        DataFilterOperator::Lt => format!("{field} < {first}"),
        DataFilterOperator::Le => format!("{field} <= {first}"),
        DataFilterOperator::Gt => format!("{field} > {first}"),
        DataFilterOperator::Ge => format!("{field} >= {first}"),
        DataFilterOperator::Contains => {
            data_filter_like_sql(&field, &values, |value| format!("%{value}%"), false, "OR")
        }
        DataFilterOperator::NotContains => {
            data_filter_like_sql(&field, &values, |value| format!("%{value}%"), true, "AND")
        }
        DataFilterOperator::StartsWith => {
            data_filter_like_sql(&field, &values, |value| format!("{value}%"), false, "OR")
        }
        DataFilterOperator::NotStartsWith => {
            data_filter_like_sql(&field, &values, |value| format!("{value}%"), true, "AND")
        }
        DataFilterOperator::EndsWith => {
            data_filter_like_sql(&field, &values, |value| format!("%{value}"), false, "OR")
        }
        DataFilterOperator::NotEndsWith => {
            data_filter_like_sql(&field, &values, |value| format!("%{value}"), true, "AND")
        }
        DataFilterOperator::IsNull => format!("{field} IS NULL"),
        DataFilterOperator::IsNotNull => format!("{field} IS NOT NULL"),
        DataFilterOperator::IsEmpty => format!("{field} = ''"),
        DataFilterOperator::IsNotEmpty => format!("{field} != ''"),
        DataFilterOperator::Between => {
            let start = values.first().copied().unwrap_or("?");
            let end = values.get(1).copied().unwrap_or("?");
            format!(
                "{field} BETWEEN {} AND {}",
                sql_quote_literal(start),
                sql_quote_literal(end)
            )
        }
        DataFilterOperator::NotBetween => {
            let start = values.first().copied().unwrap_or("?");
            let end = values.get(1).copied().unwrap_or("?");
            format!(
                "{field} NOT BETWEEN {} AND {}",
                sql_quote_literal(start),
                sql_quote_literal(end)
            )
        }
        DataFilterOperator::InList => {
            format!("{field} IN ({})", sql_literal_list(&values))
        }
        DataFilterOperator::NotInList => {
            format!("{field} NOT IN ({})", sql_literal_list(&values))
        }
    };
    Some(sql)
}

fn data_filter_multi_value_sql(
    column: &str,
    op: &str,
    joiner: &str,
    values: &[&str],
) -> String {
    let values = if values.is_empty() {
        vec!["?"]
    } else {
        values.to_vec()
    };
    let parts = values
        .iter()
        .map(|value| format!("{column}{op}{}", sql_quote_literal(value)))
        .collect::<Vec<_>>();
    if parts.len() > 1 {
        format!("({})", parts.join(format!(" {joiner} ").as_str()))
    } else {
        parts.into_iter().next().unwrap_or_default()
    }
}

fn data_filter_rules_sql(
    rules: &[DataFilterRule],
    db_kind: DatabaseKind,
    columns: &[GdbColumn],
) -> String {
    data_filter_expression_from_rules(rules, columns)
        .ok()
        .and_then(|expression| {
            fluxdb_core::filter_dialect_for(db_kind)?
                .render_with_columns(&expression, columns)
                .ok()
        })
        .unwrap_or_default()
}

fn data_filter_rules_sql_pretty(
    rules: &[DataFilterRule],
    db_kind: DatabaseKind,
    columns: &[GdbColumn],
) -> String {
    data_filter_rules_sql(rules, db_kind, columns)
}

fn parse_data_filter_rule_text(text: &str) -> Option<DataFilterRule> {
    let raw_text = trim_start_matches_case_insensitive(text.trim(), "WHERE").trim();
    let text = trim_wrapping_parentheses(raw_text).trim();
    if text.is_empty() {
        return None;
    }

    let rule = parse_data_filter_multi_value_rule(text, " OR ", DataFilterOperator::Eq)
        .or_else(|| parse_data_filter_multi_value_rule(text, " AND ", DataFilterOperator::Ne))
        .or_else(|| parse_data_filter_multi_value_rule(
            text,
            " OR ",
            DataFilterOperator::Contains,
        ))
        .or_else(|| parse_data_filter_multi_value_rule(
            text,
            " AND ",
            DataFilterOperator::NotContains,
        ))
        .or_else(|| parse_data_filter_multi_value_rule(
            text,
            " OR ",
            DataFilterOperator::StartsWith,
        ))
        .or_else(|| parse_data_filter_multi_value_rule(
            text,
            " AND ",
            DataFilterOperator::NotStartsWith,
        ))
        .or_else(|| parse_data_filter_multi_value_rule(text, " OR ", DataFilterOperator::EndsWith))
        .or_else(|| parse_data_filter_multi_value_rule(
            text,
            " AND ",
            DataFilterOperator::NotEndsWith,
        ))
        .or_else(|| parse_data_filter_single_rule(text))?;

    if data_filter_rule_text_signature(&rule) == sql_fragment_signature(text) {
        Some(rule)
    } else {
        None
    }
}

fn parse_data_filter_rules_text(text: &str) -> Option<Vec<DataFilterRule>> {
    let normalized = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let text = trim_start_matches_case_insensitive(normalized.trim(), "WHERE").trim();
    if text.is_empty() {
        return Some(Vec::new());
    }

    if let Some(rule) = parse_data_filter_rule_text(text) {
        return Some(vec![rule]);
    }

    let mut rules = Vec::new();
    for part in split_top_level_sql_and(text) {
        let part = part.trim();
        if has_wrapping_parentheses(part) {
            let inner = trim_wrapping_parentheses(part);
            let inner_parts = split_top_level_sql_and(inner);
            if inner_parts.len() > 1 {
                for inner_part in inner_parts {
                    let mut rule = parse_data_filter_rule_text(inner_part)?;
                    rule.group_depth = 1;
                    rules.push(rule);
                }
            } else if let Some(rule) = parse_data_filter_rule_text(inner) {
                rules.push(rule);
            }
        } else {
            let rule = parse_data_filter_rule_text(part)?;
            rules.push(rule);
        }
    }
    Some(rules)
}

fn split_top_level_sql_and(text: &str) -> Vec<&str> {
    split_top_level_sql_parts(text, "AND", true)
}

fn split_top_level_sql_or(text: &str) -> Vec<&str> {
    split_top_level_sql_parts(text, "OR", false)
}

fn split_top_level_sql_parts<'a>(
    text: &'a str,
    keyword: &str,
    skip_between: bool,
) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let needle = format!(" {keyword} ");
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut index = 0usize;
    let mut in_single_quote = false;
    let mut in_backtick = false;
    let mut in_double_quote = false;
    let mut between_pending = false;

    while index < text.len() {
        let ch = text[index..].chars().next().unwrap();
        match ch {
            '\'' if !in_backtick && !in_double_quote => {
                if in_single_quote && text[index + 1..].starts_with('\'') {
                    index += 2;
                    continue;
                }
                in_single_quote = !in_single_quote;
                index += ch.len_utf8();
                continue;
            }
            '`' if !in_single_quote && !in_double_quote => {
                if in_backtick && text[index + 1..].starts_with('`') {
                    index += 2;
                    continue;
                }
                in_backtick = !in_backtick;
                index += ch.len_utf8();
                continue;
            }
            '"' if !in_single_quote && !in_backtick => {
                if in_double_quote && text[index + 1..].starts_with('"') {
                    index += 2;
                    continue;
                }
                in_double_quote = !in_double_quote;
                index += ch.len_utf8();
                continue;
            }
            '(' if !in_single_quote && !in_backtick && !in_double_quote => depth += 1,
            ')' if !in_single_quote && !in_backtick && !in_double_quote => {
                depth = (depth - 1).max(0)
            }
            _ => {}
        }

        if depth == 0 && !in_single_quote && !in_backtick && !in_double_quote {
            if skip_between && is_sql_word_at(text, index, "BETWEEN") {
                between_pending = true;
            }
            if text[index..].starts_with(needle.as_str()) {
                if between_pending {
                    between_pending = false;
                    index += needle.len();
                    continue;
                }
                let part = text[start..index].trim();
                if !part.is_empty() {
                    parts.push(part);
                }
                index += needle.len();
                start = index;
                continue;
            }
        }
        index += ch.len_utf8();
    }

    let part = text[start..].trim();
    if !part.is_empty() {
        parts.push(part);
    }
    parts
}

fn parse_data_filter_multi_value_rule(
    text: &str,
    joiner: &str,
    operator: DataFilterOperator,
) -> Option<DataFilterRule> {
    let parts = if joiner == " OR " {
        split_top_level_sql_or(text)
    } else {
        split_top_level_sql_and(text)
    };
    if parts.len() <= 1 {
        return None;
    }

    let mut field = None;
    let mut values = Vec::new();
    for part in parts {
        let (part_field, part_operator, value) = parse_data_filter_simple_piece(part)?;
        if part_operator != operator {
            return None;
        }
        match field.as_deref() {
            Some(existing) if existing != part_field.as_str() => return None,
            None => field = Some(part_field),
            _ => {}
        }
        if !value.is_empty() && value != "?" && !values.contains(&value) {
            values.push(value);
        }
    }

    Some(DataFilterRule {
        enabled: true,
        field,
        operator,
        values,
        advanced_expression: None,
        typed_values: None,
        connector: fluxdb_core::FilterCombinator::And,
        group_depth: 0,
                        group_end: 0,
    })
}

fn parse_data_filter_single_rule(text: &str) -> Option<DataFilterRule> {
    parse_data_filter_null_rule(text)
        .or_else(|| parse_data_filter_between_rule(text))
        .or_else(|| parse_data_filter_in_rule(text))
        .or_else(|| parse_data_filter_like_rule(text))
        .or_else(|| parse_data_filter_comparison_rule(text))
}

fn parse_data_filter_simple_piece(text: &str) -> Option<(String, DataFilterOperator, String)> {
    parse_data_filter_like_piece(text).or_else(|| parse_data_filter_comparison_piece(text))
}

fn parse_data_filter_null_rule(text: &str) -> Option<DataFilterRule> {
    if let Some(field) = trim_suffix_case_insensitive(text, " IS NOT NULL") {
        return Some(DataFilterRule {
            enabled: true,
            field: Some(parse_sql_identifier(field)?),
            operator: DataFilterOperator::IsNotNull,
            values: Vec::new(),
            advanced_expression: None,
            typed_values: None,
            connector: fluxdb_core::FilterCombinator::And,
            group_depth: 0,
                        group_end: 0,
        });
    }
    if let Some(field) = trim_suffix_case_insensitive(text, " IS NULL") {
        return Some(DataFilterRule {
            enabled: true,
            field: Some(parse_sql_identifier(field)?),
            operator: DataFilterOperator::IsNull,
            values: Vec::new(),
            advanced_expression: None,
            typed_values: None,
            connector: fluxdb_core::FilterCombinator::And,
            group_depth: 0,
                        group_end: 0,
        });
    }
    if let Some(field) = trim_suffix_case_insensitive(text, " IS NOT EMPTY") {
        return Some(DataFilterRule {
            enabled: true,
            field: Some(parse_sql_identifier(field)?),
            operator: DataFilterOperator::IsNotEmpty,
            values: Vec::new(),
            advanced_expression: None,
            typed_values: None,
            connector: fluxdb_core::FilterCombinator::And,
            group_depth: 0,
                        group_end: 0,
        });
    }
    if let Some(field) = trim_suffix_case_insensitive(text, " IS EMPTY") {
        return Some(DataFilterRule {
            enabled: true,
            field: Some(parse_sql_identifier(field)?),
            operator: DataFilterOperator::IsEmpty,
            values: Vec::new(),
            advanced_expression: None,
            typed_values: None,
            connector: fluxdb_core::FilterCombinator::And,
            group_depth: 0,
                        group_end: 0,
        });
    }

    if let Some((field, value)) = split_once_case_insensitive(text, " != ") {
        let value = parse_sql_literal(value.trim()).unwrap_or_else(|| value.trim().to_string());
        if value.is_empty() {
            return Some(DataFilterRule {
                enabled: true,
                field: Some(parse_sql_identifier(field)?),
                operator: DataFilterOperator::IsNotEmpty,
                values: Vec::new(),
                advanced_expression: None,
                typed_values: None,
                connector: fluxdb_core::FilterCombinator::And,
                group_depth: 0,
                        group_end: 0,
            });
        }
    }
    if let Some((field, value)) = split_once_case_insensitive(text, " = ") {
        let value = parse_sql_literal(value.trim()).unwrap_or_else(|| value.trim().to_string());
        if value.is_empty() {
            return Some(DataFilterRule {
                enabled: true,
                field: Some(parse_sql_identifier(field)?),
                operator: DataFilterOperator::IsEmpty,
                values: Vec::new(),
                advanced_expression: None,
                typed_values: None,
                connector: fluxdb_core::FilterCombinator::And,
                group_depth: 0,
                        group_end: 0,
            });
        }
    }

    None
}

fn parse_data_filter_between_rule(text: &str) -> Option<DataFilterRule> {
    for (needle, operator) in [
        (" NOT BETWEEN ", DataFilterOperator::NotBetween),
        (" BETWEEN ", DataFilterOperator::Between),
    ] {
        if let Some((field, rest)) = split_once_case_insensitive(text, needle) {
            let parts = split_top_level_sql_and(rest);
            if parts.len() != 2 {
                return None;
            }
            let field = parse_sql_identifier(field)?;
            let mut values = Vec::new();
            for part in parts {
                let value = parse_sql_literal(part.trim()).unwrap_or_else(|| part.trim().to_string());
                if !value.is_empty() {
                    values.push(value);
                }
            }
            return Some(DataFilterRule {
                enabled: true,
                field: Some(field),
                operator,
                values,
                advanced_expression: None,
                typed_values: None,
                connector: fluxdb_core::FilterCombinator::And,
                group_depth: 0,
                        group_end: 0,
            });
        }
    }
    None
}

fn parse_data_filter_in_rule(text: &str) -> Option<DataFilterRule> {
    for (needle, operator) in [(" NOT IN ", DataFilterOperator::NotInList), (" IN ", DataFilterOperator::InList)] {
        if let Some((field, rest)) = split_once_case_insensitive(text, needle) {
            let rest = rest.trim();
            let rest = rest.strip_prefix('(')?.strip_suffix(')')?;
            let field = parse_sql_identifier(field)?;
            let mut values = Vec::new();
            for part in split_top_level_sql_list(rest) {
                let value = parse_sql_literal(part.trim()).unwrap_or_else(|| part.trim().to_string());
                if !value.is_empty() {
                    values.push(value);
                }
            }
            return Some(DataFilterRule {
                enabled: true,
                field: Some(field),
                operator,
                values,
                advanced_expression: None,
                typed_values: None,
                connector: fluxdb_core::FilterCombinator::And,
                group_depth: 0,
                        group_end: 0,
            });
        }
    }
    None
}

fn parse_data_filter_like_rule(text: &str) -> Option<DataFilterRule> {
    let (field, operator, parsed_value) = parse_data_filter_like_piece(text)?;
    let values = (!parsed_value.is_empty() && parsed_value != "?")
        .then_some(parsed_value)
        .into_iter()
        .collect();
    Some(DataFilterRule {
        enabled: true,
        field: Some(field),
        operator,
        values,
        advanced_expression: None,
        typed_values: None,
        connector: fluxdb_core::FilterCombinator::And,
        group_depth: 0,
                        group_end: 0,
    })
}

fn parse_data_filter_comparison_rule(text: &str) -> Option<DataFilterRule> {
    let (field, operator, parsed_value) = parse_data_filter_comparison_piece(text)?;
    let values = (!parsed_value.is_empty() && parsed_value != "?")
        .then_some(parsed_value)
        .into_iter()
        .collect();
    Some(DataFilterRule {
        enabled: true,
        field: Some(field),
        operator,
        values,
        advanced_expression: None,
        typed_values: None,
        connector: fluxdb_core::FilterCombinator::And,
        group_depth: 0,
                        group_end: 0,
    })
}

fn parse_data_filter_like_piece(text: &str) -> Option<(String, DataFilterOperator, String)> {
    for (needle, operator) in [
        (" NOT LIKE ", DataFilterOperator::NotContains),
        (" LIKE ", DataFilterOperator::Contains),
    ] {
        if let Some((field, value)) = split_once_case_insensitive(text, needle) {
            let field = parse_sql_identifier(field)?;
            let value = parse_sql_literal(value.trim()).unwrap_or_else(|| value.trim().to_string());
            let (operator, value) = normalize_like_operator(operator, value);
            return Some((field, operator, value));
        }
    }
    None
}

fn parse_data_filter_comparison_piece(text: &str) -> Option<(String, DataFilterOperator, String)> {
    for (needle, operator) in [
        (" != ", DataFilterOperator::Ne),
        (" >= ", DataFilterOperator::Ge),
        (" <= ", DataFilterOperator::Le),
        (" = ", DataFilterOperator::Eq),
        (" > ", DataFilterOperator::Gt),
        (" < ", DataFilterOperator::Lt),
    ] {
        if let Some((field, value)) = split_once_case_insensitive(text, needle) {
            let field = parse_sql_identifier(field)?;
            let value = parse_sql_literal(value.trim()).unwrap_or_else(|| value.trim().to_string());
            return Some((field, operator, value));
        }
    }
    None
}

fn normalize_like_operator(
    operator: DataFilterOperator,
    value: String,
) -> (DataFilterOperator, String) {
    match operator {
        DataFilterOperator::Contains if value.starts_with('%') && value.ends_with('%') => {
            (DataFilterOperator::Contains, trim_like_percent(&value))
        }
        DataFilterOperator::Contains if value.ends_with('%') => {
            (DataFilterOperator::StartsWith, trim_like_percent(&value))
        }
        DataFilterOperator::Contains if value.starts_with('%') => {
            (DataFilterOperator::EndsWith, trim_like_percent(&value))
        }
        DataFilterOperator::NotContains if value.starts_with('%') && value.ends_with('%') => {
            (DataFilterOperator::NotContains, trim_like_percent(&value))
        }
        DataFilterOperator::NotContains if value.ends_with('%') => {
            (DataFilterOperator::NotStartsWith, trim_like_percent(&value))
        }
        DataFilterOperator::NotContains if value.starts_with('%') => {
            (DataFilterOperator::NotEndsWith, trim_like_percent(&value))
        }
        _ => (operator, value),
    }
}

fn split_top_level_sql_list(text: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut start = 0usize;
    let mut index = 0usize;
    let mut in_single_quote = false;
    let mut in_backtick = false;
    let mut in_double_quote = false;

    while index < text.len() {
        let ch = text[index..].chars().next().unwrap();
        match ch {
            '\'' if !in_backtick && !in_double_quote => {
                if in_single_quote && text[index + 1..].starts_with('\'') {
                    index += 2;
                    continue;
                }
                in_single_quote = !in_single_quote;
                index += ch.len_utf8();
                continue;
            }
            '`' if !in_single_quote && !in_double_quote => {
                if in_backtick && text[index + 1..].starts_with('`') {
                    index += 2;
                    continue;
                }
                in_backtick = !in_backtick;
                index += ch.len_utf8();
                continue;
            }
            '"' if !in_single_quote && !in_backtick => {
                if in_double_quote && text[index + 1..].starts_with('"') {
                    index += 2;
                    continue;
                }
                in_double_quote = !in_double_quote;
                index += ch.len_utf8();
                continue;
            }
            ',' if !in_single_quote && !in_backtick && !in_double_quote => {
                let item = text[start..index].trim();
                if !item.is_empty() {
                    items.push(item);
                }
                index += ch.len_utf8();
                start = index;
                continue;
            }
            _ => {}
        }
        index += ch.len_utf8();
    }

    let item = text[start..].trim();
    if !item.is_empty() {
        items.push(item);
    }
    items
}

fn trim_start_matches_case_insensitive<'a>(text: &'a str, prefix: &str) -> &'a str {
    if text
        .get(..prefix.len())
        .is_some_and(|value| value.eq_ignore_ascii_case(prefix))
    {
        &text[prefix.len()..]
    } else {
        text
    }
}

fn trim_suffix_case_insensitive<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let start = text.len().checked_sub(suffix.len())?;
    let tail = text.get(start..)?;
    tail.eq_ignore_ascii_case(suffix)
        .then(|| &text[..start])
}

fn is_sql_word_at(text: &str, index: usize, word: &str) -> bool {
    let end = index + word.len();
    let Some(slice) = text.get(index..end) else {
        return false;
    };
    if !slice.eq_ignore_ascii_case(word) {
        return false;
    }
    if index > 0 {
        let prev = text.as_bytes()[index - 1];
        if prev.is_ascii_alphanumeric() || prev == b'_' {
            return false;
        }
    }
    if end < text.len() {
        let next = text.as_bytes()[end];
        if next.is_ascii_alphanumeric() || next == b'_' {
            return false;
        }
    }
    true
}

fn data_filter_rule_text_signature(rule: &DataFilterRule) -> String {
    // 签名会归一化反引号和双引号，因此可固定用 MySQL 生成期望文本。
    data_filter_rule_sql(rule, DatabaseKind::MySql)
        .map(|sql| sql_fragment_signature(trim_wrapping_parentheses(sql.as_str())))
        .unwrap_or_default()
}

fn sql_fragment_signature(text: &str) -> String {
    let mut out = String::new();
    let mut index = 0usize;
    let mut in_single_quote = false;
    let mut in_backtick = false;
    let mut in_double_quote = false;

    while index < text.len() {
        let ch = text[index..].chars().next().unwrap();
        match ch {
            '\'' if !in_backtick && !in_double_quote => {
                in_single_quote = !in_single_quote;
                out.push(ch);
            }
            '`' if !in_single_quote && !in_double_quote => {
                if in_backtick && text[index + 1..].starts_with('`') {
                    out.push('`');
                    index += 2;
                    continue;
                }
                in_backtick = !in_backtick;
            }
            '"' if !in_single_quote && !in_backtick => {
                if in_double_quote && text[index + 1..].starts_with('"') {
                    out.push('"');
                    index += 2;
                    continue;
                }
                in_double_quote = !in_double_quote;
            }
            _ if in_single_quote || in_backtick || in_double_quote => {
                out.push(ch);
            }
            _ if ch.is_whitespace() => {}
            _ => out.extend(ch.to_uppercase()),
        }
        index += ch.len_utf8();
    }

    out
}

fn parse_data_sort_rules_text(text: &str) -> Option<Vec<DataSortRule>> {
    let text = trim_start_matches_case_insensitive(text.trim(), "ORDER BY").trim();
    if text.is_empty() {
        return Some(Vec::new());
    }

    let mut rules = Vec::new();
    for part in split_top_level_sql_list(text) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (field, direction) = match split_last_whitespace(part) {
            Some((field, direction))
                if direction.eq_ignore_ascii_case("ASC")
                    || direction.eq_ignore_ascii_case("DESC") =>
            {
                (field, direction)
            }
            _ => (part, "ASC"),
        };
        let field = parse_sql_identifier(field)?;
        let ascending = !direction.eq_ignore_ascii_case("DESC");
        rules.push(DataSortRule {
            enabled: true,
            field,
            ascending,
        });
    }
    Some(rules)
}

fn parse_data_editor_sql_text(text: &str) -> Option<ParsedDataEditorSqlText> {
    let text = text.trim().trim_end_matches(';').trim();
    if !text
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("SELECT"))
    {
        return None;
    }
    if find_top_level_sql_keyword(text, "JOIN").is_some()
        || find_top_level_sql_keyword(text, "GROUP BY").is_some()
        || find_top_level_sql_keyword(text, "HAVING").is_some()
    {
        return None;
    }

    let where_start = find_top_level_sql_keyword(text, "WHERE");
    let order_start = find_top_level_sql_keyword(text, "ORDER BY");
    let limit_start = find_top_level_sql_keyword(text, "LIMIT");
    let offset_start = find_top_level_sql_keyword(text, "OFFSET");

    let filter_text = where_start
        .map(|start| {
            let end = [order_start, limit_start, offset_start]
                .into_iter()
                .flatten()
                .filter(|end| *end > start)
                .min()
                .unwrap_or(text.len());
            text[start + "WHERE".len()..end].trim().to_string()
        })
        .unwrap_or_default();
    let sort_text = order_start
        .map(|start| {
            let end = [limit_start, offset_start]
                .into_iter()
                .flatten()
                .filter(|end| *end > start)
                .min()
                .unwrap_or(text.len());
            text[start + "ORDER BY".len()..end].trim().to_string()
        })
        .unwrap_or_default();
    let limit = limit_start.and_then(|start| {
        text[start + "LIMIT".len()..]
            .split_whitespace()
            .next()
            .and_then(|limit| limit.parse::<u64>().ok())
    });

    parse_data_filter_rules_text(&filter_text)?;
    parse_data_sort_rules_text(&sort_text)?;

    Some(ParsedDataEditorSqlText {
        filter_text,
        sort_text,
        limit,
    })
}

fn sql_text_selection_offset(
    text: &str,
    bounds: Option<&Bounds<Pixels>>,
    position: Point<Pixels>,
) -> usize {
    let Some(bounds) = bounds else {
        return 0;
    };
    let char_index = if position.x <= bounds.left() {
        0
    } else if position.x >= bounds.right() {
        sql_char_count(text)
    } else {
        ((position.x - bounds.left()) / sql_selection_char_width()).floor() as usize
    };
    byte_index_for_char_index(text, char_index)
}

fn byte_index_for_char_index(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map(|(index, _)| index)
        .unwrap_or(text.len())
}

fn sql_char_count(text: &str) -> usize {
    text.chars().count()
}

fn sql_prefix_char_count(text: &str, byte_index: usize) -> usize {
    text.char_indices()
        .take_while(|(index, _)| *index < byte_index.min(text.len()))
        .count()
}

fn sql_selection_char_width() -> Pixels {
    px(7.3)
}

fn find_top_level_sql_keyword(text: &str, keyword: &str) -> Option<usize> {
    let upper_text = text.to_ascii_uppercase();
    let upper_keyword = keyword.to_ascii_uppercase();
    let mut depth = 0i32;
    let mut in_single_quote = false;
    let mut in_backtick = false;
    let mut in_double_quote = false;
    let mut index = 0usize;

    while index < text.len() {
        let ch = text[index..].chars().next().unwrap();
        match ch {
            '\'' if !in_backtick && !in_double_quote => {
                if in_single_quote && text[index + 1..].starts_with('\'') {
                    index += 2;
                    continue;
                }
                in_single_quote = !in_single_quote;
                index += ch.len_utf8();
                continue;
            }
            '`' if !in_single_quote && !in_double_quote => {
                if in_backtick && text[index + 1..].starts_with('`') {
                    index += 2;
                    continue;
                }
                in_backtick = !in_backtick;
                index += ch.len_utf8();
                continue;
            }
            '"' if !in_single_quote && !in_backtick => {
                if in_double_quote && text[index + 1..].starts_with('"') {
                    index += 2;
                    continue;
                }
                in_double_quote = !in_double_quote;
                index += ch.len_utf8();
                continue;
            }
            '(' if !in_single_quote && !in_backtick && !in_double_quote => depth += 1,
            ')' if !in_single_quote && !in_backtick && !in_double_quote => {
                depth = (depth - 1).max(0)
            }
            _ => {}
        }

        if depth == 0
            && !in_single_quote
            && !in_backtick
            && !in_double_quote
            && upper_text[index..].starts_with(&upper_keyword)
            && sql_keyword_boundary(text, index, keyword.len())
        {
            return Some(index);
        }
        index += ch.len_utf8();
    }
    None
}

fn sql_keyword_boundary(text: &str, start: usize, len: usize) -> bool {
    let before = text[..start].chars().next_back();
    let after = text[start + len..].chars().next();
    !before.is_some_and(is_sql_identifier_char) && !after.is_some_and(is_sql_identifier_char)
}

fn is_sql_identifier_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '`' || ch == '"'
}

fn data_sort_rules_after_header_sort(
    current: &[DataSortRule],
    field: String,
    direction: Option<DataTableSortDirection>,
) -> Vec<DataSortRule> {
    let mut rules = current.to_vec();
    match direction {
        Some(direction) => {
            let ascending = direction == DataTableSortDirection::Ascending;
            if let Some(rule) = rules.iter_mut().find(|rule| rule.field == field) {
                rule.enabled = true;
                rule.ascending = ascending;
            } else {
                rules.push(DataSortRule {
                    enabled: true,
                    field,
                    ascending,
                });
            }
        }
        None => {
            rules.retain(|rule| rule.field != field);
        }
    }
    rules
}

fn data_sort_rules_text(rules: &[DataSortRule], db_kind: DatabaseKind) -> String {
    rules
        .iter()
        .filter(|rule| rule.enabled)
        .map(|rule| {
            format!(
                "{} {}",
                sql_quote_ident(&rule.field, db_kind),
                if rule.ascending { "ASC" } else { "DESC" }
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn next_app_message(
    current: Option<&AppMessage>,
    text: impl Into<String>,
    kind: AppMessageKind,
) -> AppMessage {
    AppMessage {
        id: current.map(|message| message.id + 1).unwrap_or(1),
        text: text.into(),
        kind,
    }
}

fn trim_wrapping_parentheses(text: &str) -> &str {
    let text = text.trim();
    if has_wrapping_parentheses(text) {
        text[1..text.len() - 1].trim()
    } else {
        text
    }
}

fn has_wrapping_parentheses(text: &str) -> bool {
    let text = text.trim();
    text.starts_with('(') && text.ends_with(')') && text.len() > 2
}

fn split_once_case_insensitive<'a>(text: &'a str, needle: &str) -> Option<(&'a str, &'a str)> {
    let index = text
        .to_ascii_uppercase()
        .find(&needle.to_ascii_uppercase())?;
    Some((&text[..index], &text[index + needle.len()..]))
}

fn split_last_whitespace(text: &str) -> Option<(&str, &str)> {
    let index = text.rfind(char::is_whitespace)?;
    Some((&text[..index], text[index..].trim()))
}

fn parse_sql_identifier(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if text.starts_with('`') && text.ends_with('`') && text.len() >= 2 {
        Some(text[1..text.len() - 1].replace("``", "`"))
    } else if text.starts_with('"') && text.ends_with('"') && text.len() >= 2 {
        Some(text[1..text.len() - 1].replace("\"\"", "\""))
    } else if text.chars().all(|ch| ch.is_alphanumeric() || ch == '_') {
        Some(text.to_string())
    } else {
        None
    }
}

fn parse_sql_literal(text: &str) -> Option<String> {
    let text = text.trim();
    if text.starts_with('\'') && text.ends_with('\'') && text.len() >= 2 {
        Some(text[1..text.len() - 1].replace("''", "'"))
    } else if text == "?" {
        Some(text.to_string())
    } else {
        None
    }
}

fn trim_like_percent(value: &str) -> String {
    value
        .trim_start_matches('%')
        .trim_end_matches('%')
        .to_string()
}

fn data_filter_like_sql(
    field: &str,
    values: &[&str],
    pattern: impl Fn(&str) -> String,
    negative: bool,
    joiner: &str,
) -> String {
    let values = if values.is_empty() {
        vec!["?"]
    } else {
        values.to_vec()
    };
    let operator = if negative { "NOT LIKE" } else { "LIKE" };
    values
        .iter()
        .map(|value| {
            format!(
                "{field} {operator} {}",
                sql_quote_literal(pattern(value).as_str())
            )
        })
        .collect::<Vec<_>>()
        .join(format!(" {joiner} ").as_str())
}

/// 按方言限定对象名（标识符引用规则统一收敛到 `SqlDialect::qualified_object_name`）。
fn sql_qualified_object_name(object: &ObjectPath, db_kind: DatabaseKind) -> String {
    sql_dialect(db_kind).qualified_object_name(object)
}

/// 按方言引用标识符（引用规则统一收敛到 `SqlDialect::quote_identifier`）。
fn sql_quote_ident(value: &str, db_kind: DatabaseKind) -> String {
    sql_dialect(db_kind).quote_identifier(value)
}

fn sql_quote_literal(value: &str) -> String {
    if value == "?" {
        "?".to_string()
    } else {
        format!("'{}'", value.replace('\'', "''"))
    }
}

fn sql_literal_list(values: &[&str]) -> String {
    if values.is_empty() {
        return "?".to_string();
    }
    values
        .iter()
        .map(|value| sql_quote_literal(value))
        .collect::<Vec<_>>()
        .join(", ")
}

fn data_change_statement_count(changes: &DataChangeSet) -> usize {
    changes.inserts.len() + changes.updates.len() + changes.deletes.len()
}

fn data_change_item_count(changes: &DataChangeSet) -> usize {
    changes.dirty_cell_count() + changes.deletes.len()
}

fn data_change_sql_preview(
    page: &DataPage,
    changes: &DataChangeSet,
    db_kind: DatabaseKind,
) -> String {
    let table = sql_qualified_object_name(&changes.object, db_kind);
    let mut statements = Vec::new();

    for update in &changes.updates {
        if update.cells.is_empty() {
            continue;
        }
        let assignments = update
            .cells
            .iter()
            .map(|cell| {
                format!(
                    "{} = {}",
                    sql_quote_ident(&cell.column, db_kind),
                    // 流式写入的正文不在内存里：预览只说明规模，不编造一份可执行的字面量。
                    match cell.value.stream() {
                        Some(stream) => format!(
                            "NULL /* 超大字段：共 {} 字节，需按内容引用分块写入 */",
                            stream.byte_length
                        ),
                        None => sql_preview_cell_literal(cell.value.placeholder(), db_kind),
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let where_clause = row_identity_sql(&update.identity, db_kind);
        statements.push(row_update_statement(
            db_kind,
            &table,
            &assignments,
            &where_clause,
        ));
    }

    for row in &changes.inserts {
        let insert_values = page
            .columns
            .iter()
            .zip(row.values.iter())
            .filter(|(_, value)| !matches!(value, CellValue::Null))
            .collect::<Vec<_>>();
        if insert_values.is_empty() {
            statements.push(format!("INSERT INTO {table} DEFAULT VALUES;"));
            continue;
        }
        let column_names = insert_values
            .iter()
            .map(|(column, _)| sql_quote_ident(&column.name, db_kind))
            .collect::<Vec<_>>();
        let values = insert_values
            .iter()
            .map(|(_, value)| sql_preview_cell_literal(value, db_kind))
            .collect::<Vec<_>>();
        statements.push(format!(
            "INSERT INTO {table} ({}) VALUES ({});",
            column_names.join(", "),
            values.join(", ")
        ));
    }

    for identity in &changes.deletes {
        statements.push(row_delete_statement(
            db_kind,
            &table,
            &row_identity_sql(identity, db_kind),
        ));
    }

    if statements.is_empty() {
        return tr("app.filter.no_pending_sql_comment").to_string();
    }
    let sql = statements.join("\n");
    // 预览/复制不是实际提交的语句：执行前还会校验命中恰好 1 行，并补
    // `SETTINGS mutations_sync = 2`。注释随 SQL 一起复制，避免裸执行命中重复行。
    if db_kind == DatabaseKind::ClickHouse {
        format!("{}\n{sql}", tr("app.filter.clickhouse_guard_comment"))
    } else {
        sql
    }
}

fn row_fields_for_page(page: &DataPage, row: usize) -> Option<Vec<RowFieldSnapshot>> {
    let row = page.rows.get(row)?;
    Some(
        page.columns
            .iter()
            .enumerate()
            .map(|(index, column)| RowFieldSnapshot {
                index: index + 1,
                name: column.name.clone(),
                type_name: column
                    .type_name
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
                primary_key: column.primary_key,
                comment: column.comment.clone(),
                value: row.values.get(index).cloned().unwrap_or(CellValue::Null),
            })
            .collect(),
    )
}

fn row_json_text(fields: &[RowFieldSnapshot]) -> String {
    serde_json::to_string_pretty(&row_json_value(fields)).unwrap_or_default()
}

fn row_json_array_text(rows: &[&[RowFieldSnapshot]]) -> String {
    serde_json::to_string_pretty(&serde_json::Value::Array(
        rows.iter().map(|fields| row_json_value(fields)).collect(),
    ))
    .unwrap_or_default()
}

fn row_json_value(fields: &[RowFieldSnapshot]) -> serde_json::Value {
    let mut object = serde_json::Map::new();
    for field in fields {
        object.insert(field.name.clone(), cell_value_json(&field.value));
    }
    serde_json::Value::Object(object)
}

fn cell_value_json(value: &CellValue) -> serde_json::Value {
    match value {
        CellValue::Null => serde_json::Value::Null,
        CellValue::Bool(value) => serde_json::Value::Bool(*value),
        CellValue::I64(value) => serde_json::json!(value),
        CellValue::F64(value) => serde_json::json!(value),
        CellValue::Text(value) | CellValue::Json(value) => serde_json::Value::String(value.clone()),
        CellValue::Bytes(value) => {
            serde_json::Value::String(format!("(BLOB) {} bytes", value.len()))
        }
        // 预览不是完整值：带标记输出，避免导出/复制出来的 JSON 被当成真数据。
        CellValue::TruncatedText { .. } => serde_json::Value::String(value.display_label()),
        // 超大字段同样只导出预览文本（display_label 已带「仅预览」说明）。
        CellValue::LargeValue(_) => serde_json::Value::String(value.display_label()),
        CellValue::BinarySummary(_) => serde_json::Value::String(value.display_label()),
    }
}

fn row_tsv_text(fields: &[RowFieldSnapshot]) -> String {
    row_tsv_rows_text(&[fields])
}

fn row_tsv_rows_text(rows: &[&[RowFieldSnapshot]]) -> String {
    let Some(fields) = rows.first() else {
        return String::new();
    };
    let header = fields
        .iter()
        .map(|field| tsv_cell(field.name.as_str()))
        .collect::<Vec<_>>()
        .join("\t");
    let values = rows
        .iter()
        .map(|fields| {
            fields
                .iter()
                .map(|field| tsv_cell(cell_value_label(&field.value).as_str()))
                .collect::<Vec<_>>()
                .join("\t")
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{header}\n{values}")
}

fn tsv_cell(value: &str) -> String {
    value.replace(['\t', '\r', '\n'], " ")
}

fn row_insert_sql(
    object: &ObjectPath,
    fields: &[RowFieldSnapshot],
    skip_primary_key: bool,
    db_kind: DatabaseKind,
) -> String {
    let values = fields
        .iter()
        .filter(|field| !(skip_primary_key && field.primary_key))
        .filter(|field| !matches!(field.value, CellValue::Null))
        .collect::<Vec<_>>();
    let table = sql_qualified_object_name(object, db_kind);
    if values.is_empty() {
        return format!("INSERT INTO {table} DEFAULT VALUES;");
    }
    let columns = values
        .iter()
        .map(|field| sql_quote_ident(&field.name, db_kind))
        .collect::<Vec<_>>()
        .join(", ");
    let literals = values
        .iter()
        .map(|field| sql_preview_cell_literal(&field.value, db_kind))
        .collect::<Vec<_>>()
        .join(", ");
    format!("INSERT INTO {table} ({columns}) VALUES ({literals});")
}

fn row_update_sql(object: &ObjectPath, fields: &[RowFieldSnapshot], db_kind: DatabaseKind) -> String {
    let assignments = fields
        .iter()
        .filter(|field| !field.primary_key)
        .map(|field| {
            format!(
                "{} = {}",
                sql_quote_ident(&field.name, db_kind),
                sql_preview_cell_literal(&field.value, db_kind)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let identity = fields
        .iter()
        .filter(|field| field.primary_key)
        .map(|field| {
            format!(
                "{} = {}",
                sql_quote_ident(&field.name, db_kind),
                sql_preview_cell_literal(&field.value, db_kind)
            )
        })
        .collect::<Vec<_>>()
        .join(" AND ");
    let where_clause = if identity.is_empty() {
        "1 = 0"
    } else {
        identity.as_str()
    };
    row_update_statement(
        db_kind,
        &sql_qualified_object_name(object, db_kind),
        &assignments,
        &where_clause,
    )
}

/// ClickHouse 的行更新/删除走 `ALTER TABLE` mutation；其余方言沿用 UPDATE/DELETE。
fn row_update_statement(
    db_kind: DatabaseKind,
    table: &str,
    assignments: &str,
    where_clause: &str,
) -> String {
    if db_kind == DatabaseKind::ClickHouse {
        format!("ALTER TABLE {table} UPDATE {assignments} WHERE {where_clause};")
    } else {
        format!("UPDATE {table} SET {assignments} WHERE {where_clause};")
    }
}

fn row_delete_statement(db_kind: DatabaseKind, table: &str, where_clause: &str) -> String {
    if db_kind == DatabaseKind::ClickHouse {
        format!("ALTER TABLE {table} DELETE WHERE {where_clause};")
    } else {
        format!("DELETE FROM {table} WHERE {where_clause};")
    }
}

fn row_identity_sql(identity: &RowIdentity, db_kind: DatabaseKind) -> String {
    if identity.values.is_empty() {
        return "1 = 0".to_string();
    }
    identity
        .values
        .iter()
        .map(|(column, value)| {
            format!(
                "{} = {}",
                sql_quote_ident(column, db_kind),
                sql_preview_cell_literal(value, db_kind)
            )
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// 单元格 SQL 字面量（按方言）：PG bytea 用 `'\x..'::bytea`（`X'..'` 非法）、jsonb 用 `::jsonb`；
/// MySQL/SQLite 保持 `X'..'`、裸文本。
fn sql_preview_cell_literal(value: &CellValue, db_kind: DatabaseKind) -> String {
    let is_pg = db_kind.is_postgres_family();
    match value {
        CellValue::Null => "NULL".to_string(),
        CellValue::Bool(true) => "TRUE".to_string(),
        CellValue::Bool(false) => "FALSE".to_string(),
        CellValue::I64(value) => value.to_string(),
        CellValue::F64(value) => value.to_string(),
        // JSON 在 PG 需显式转 jsonb（文本字面量对 jsonb 列可隐式，但显式更稳且语义明确）。
        CellValue::Json(value) => {
            if is_pg {
                format!("{}::jsonb", sql_quote_literal(value))
            } else {
                sql_quote_literal(value)
            }
        }
        CellValue::Text(value) => sql_quote_literal(value),
        // 只有预览时不能渲染成可执行字面量：半截值会覆盖真数据。
        CellValue::TruncatedText { total_chars, .. } => {
            format!("NULL /* 截断的 CLOB：共 {total_chars} 字符，需完整读取 */")
        }
        // 同理：超大字段只有预览，不能渲染成会覆盖真值的字面量。
        CellValue::LargeValue(large) => match large.byte_length {
            Some(length) => format!("NULL /* 超大字段：共 {length} 字节，需按内容引用读取 */"),
            None => "NULL /* 超大字段：完整大小未知，需按内容引用读取 */".to_string(),
        },
        CellValue::BinarySummary(_) => "NULL".to_string(),
        CellValue::Bytes(value) => {
            let hex = value
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            if is_pg {
                // PG hex bytea 字面量：'\xDEADBEEF'::bytea。
                format!("'\\x{hex}'::bytea")
            } else {
                format!("X'{}'", hex.to_uppercase())
            }
        }
    }
}

#[cfg(test)]
mod sql_parser_tests {
    use super::*;

    #[test]
    fn sql_panel_parses_multibyte_literals_and_nested_conditions() {
        let sql = "SELECT * FROM `fluxdb_demo`.`customers` WHERE (`id` = 1 OR ((`signup_date` < '2026-01-05' AND `signup_date` >= '2026-04-19') OR `name` LIKE '%等等%')) LIMIT 100";

        let parsed = parse_data_editor_sql_text(sql).expect("multibyte SQL panel text");

        assert_eq!(
            parsed.filter_text,
            "(`id` = 1 OR ((`signup_date` < '2026-01-05' AND `signup_date` >= '2026-04-19') OR `name` LIKE '%等等%'))"
        );
        assert_eq!(parsed.limit, Some(100));
    }

    #[test]
    fn suffix_trimming_does_not_split_multibyte_text() {
        assert_eq!(
            trim_suffix_case_insensitive("name LIKE '%等等%' IS NULL", " IS NULL"),
            Some("name LIKE '%等等%'")
        );
        assert_eq!(
            trim_suffix_case_insensitive("名字 IS NULL", " IS NULL"),
            Some("名字")
        );
    }

    fn single_update_preview(db_kind: DatabaseKind) -> String {
        let page = DataPage {
            columns: Vec::new(),
            rows: Vec::new(),
            offset: 0,
            limit: 0,
            has_more: false,
            incomplete: None,
        };
        let changes = DataChangeSet {
            object: ObjectPath {
                connection_id: ConnectionId(0),
                database: Some("demo_ch".into()),
                schema: None,
                name: "countries".into(),
                kind: ObjectKind::Table,
            },
            inserts: Vec::new(),
            updates: vec![fluxdb_core::RowUpdate {
                identity: RowIdentity {
                    values: [("region".to_string(), CellValue::Text("Asia".into()))]
                        .into_iter()
                        .collect(),
                },
                cells: vec![CellUpdate::new("region", CellValue::Text("Asia1".into()))],
            }],
            deletes: Vec::new(),
            insert_intents: None,
        };
        data_change_sql_preview(&page, &changes, db_kind)
    }

    #[test]
    fn clickhouse_preview_warns_before_the_mutation_sql() {
        let preview = single_update_preview(DatabaseKind::ClickHouse);
        let sql = "ALTER TABLE `demo_ch`.`countries` UPDATE `region` = 'Asia1' \
                   WHERE `region` = 'Asia';";
        assert!(preview.ends_with(sql), "{preview}");
        // 第一行是随 SQL 一起复制的提示注释，避免裸执行命中重复行。
        assert_eq!(preview.lines().count(), 2, "{preview}");
    }

    #[test]
    fn other_dialects_preview_only_sql() {
        let preview = single_update_preview(DatabaseKind::MySql);
        assert_eq!(
            preview,
            "UPDATE `demo_ch`.`countries` SET `region` = 'Asia1' WHERE `region` = 'Asia';"
        );
    }

    #[test]
    fn clickhouse_row_sql_uses_alter_table_mutations() {
        assert_eq!(
            row_update_statement(DatabaseKind::ClickHouse, "`db`.`t`", "`a` = 1", "`id` = 2"),
            "ALTER TABLE `db`.`t` UPDATE `a` = 1 WHERE `id` = 2;"
        );
        assert_eq!(
            row_delete_statement(DatabaseKind::ClickHouse, "`db`.`t`", "`id` = 2"),
            "ALTER TABLE `db`.`t` DELETE WHERE `id` = 2;"
        );
        assert_eq!(
            row_update_statement(DatabaseKind::MySql, "`db`.`t`", "`a` = 1", "`id` = 2"),
            "UPDATE `db`.`t` SET `a` = 1 WHERE `id` = 2;"
        );
        assert_eq!(
            row_delete_statement(DatabaseKind::MySql, "`db`.`t`", "`id` = 2"),
            "DELETE FROM `db`.`t` WHERE `id` = 2;"
        );
    }
}
