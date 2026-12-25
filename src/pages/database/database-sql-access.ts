import type { ResourceCapabilities } from "@/lib/api/database";

type SqlTokenKind = "word" | "identifier" | "literal" | "number" | "symbol";
type SqlToken = { kind: SqlTokenKind; value: string };
export type DatabaseSqlClassification = "read" | "write" | "ddl" | "unknown";

const WRITE_KEYWORDS = new Set([
  "insert", "update", "delete", "replace", "upsert", "merge", "load", "call", "do",
  "set", "use", "begin", "start", "commit", "rollback", "savepoint", "release",
  "lock", "unlock", "grant", "revoke", "flush", "kill", "get_lock", "release_lock",
  "last_insert_id",
]);

const DDL_KEYWORDS = new Set([
  "create", "alter", "drop", "truncate", "rename", "comment", "analyze", "optimize",
  "repair", "install", "uninstall",
]);

const CLAUSE_KEYWORDS = new Set([
  "from", "where", "group", "order", "having", "limit", "offset", "join", "inner",
  "left", "right", "full", "cross", "outer", "on", "union", "intersect", "except",
  "window", "qualify", "as", "by", "and", "or", "like", "between", "in", "is",
]);

const RESERVED_NAMES = new Set([
  ...CLAUSE_KEYWORDS, "select", "with", "distinct", "all", "into", "not", "null", "true", "false",
]);

const EXPRESSION_CLAUSES = new Set(["where", "having", "on", "and", "or", "like", "between", "is"]);
const UNARY_OPERATORS = new Set(["+", "-", "!", "~"]);
const EXPRESSION_PREFIXES = new Set(["(", "@", ".", "?", ...UNARY_OPERATORS]);
// Keep compound operators intact when checking their adjacent operands.
const COMPOUND_OPERATORS = ["<=>", "<=", ">=", "<>", "!=", "<<", ">>", "&&", "||", ":="];
const BINARY_OPERATORS = new Set(["=", "/", "%", "<", ">", "|", "&", "^", ...COMPOUND_OPERATORS]);
const TRAILING_OPERATORS = new Set([",", ".", "=", "+", "-", "/", "%", "<", ">", "!", "|", "&", ":"]);

function isWord(token: SqlToken | undefined, value?: string): boolean {
  return token?.kind === "word" && (value === undefined || token.value === value);
}

function isNameToken(token: SqlToken | undefined): boolean {
  return token?.kind === "identifier" || (token?.kind === "word" && !RESERVED_NAMES.has(token.value));
}

function isRelationStart(token: SqlToken | undefined): boolean {
  return isNameToken(token) || token?.value === "(";
}

function startsExpression(token: SqlToken | undefined): boolean {
  if (!token) return false;
  if (token.kind === "word") return !CLAUSE_KEYWORDS.has(token.value) && token.value !== "select";
  return token.kind !== "symbol" || EXPRESSION_PREFIXES.has(token.value);
}

function hasIncompleteOperator(tokens: SqlToken[], index: number): boolean {
  const operator = tokens[index].value;
  const previous = tokens[index - 1];
  const next = tokens[index + 1];
  if (UNARY_OPERATORS.has(operator)) return !startsExpression(next);

  const hasLeftOperand = previous?.kind === "word"
    ? !CLAUSE_KEYWORDS.has(previous.value) && !["select", "distinct", "all"].includes(previous.value)
    : previous !== undefined && (previous.kind !== "symbol" || [")", "?"].includes(previous.value));
  if (operator === "*" && !hasLeftOperand) return false;
  return (operator === "*" || BINARY_OPERATORS.has(operator)) && (!hasLeftOperand || !startsExpression(next));
}

function skipParenthesized(tokens: SqlToken[], start: number): number | null {
  if (tokens[start]?.value !== "(") return null;
  let depth = 0;
  for (let index = start; index < tokens.length; index += 1) {
    if (tokens[index].value === "(") depth += 1;
    if (tokens[index].value === ")") {
      depth -= 1;
      if (depth === 0) return index + 1;
    }
  }
  return null;
}

function selectAfterWith(tokens: SqlToken[], nesting = 0): SqlToken[] | null {
  if (!isWord(tokens[0], "with")) return null;
  // Bound the client-side scan for deeply nested CTEs pasted into the editor.
  if (nesting >= 32) return null;
  let index = 1;
  if (isWord(tokens[index], "recursive")) index += 1;

  while (index < tokens.length) {
    if (!isNameToken(tokens[index])) return null;
    index += 1;

    if (tokens[index]?.value === "(") {
      const afterColumns = skipParenthesized(tokens, index);
      if (afterColumns === null) return null;
      const columns = tokens.slice(index + 1, afterColumns - 1);
      if (columns.length % 2 === 0 || !columns.every((token, offset) => (
        offset % 2 === 0 ? isNameToken(token) : token.value === ","
      ))) return null;
      index = afterColumns;
    }

    if (!isWord(tokens[index], "as")) return null;
    index += 1;
    if (tokens[index]?.value !== "(") return null;
    const afterQuery = skipParenthesized(tokens, index);
    if (afterQuery === null) return null;
    const body = tokens.slice(index + 1, afterQuery - 1);
    const bodySelect = isWord(body[0], "with") ? selectAfterWith(body, nesting + 1) : body;
    if (!bodySelect || hasIncompleteSelect(bodySelect)) return null;
    index = afterQuery;

    if (tokens[index]?.value !== ",") break;
    index += 1;
  }

  return isWord(tokens[index], "select") ? tokens.slice(index) : null;
}

function projectionStart(tokens: SqlToken[], selectIndex: number): number {
  const first = selectIndex + 1;
  return isWord(tokens[first], "distinct") || isWord(tokens[first], "all") ? first + 1 : first;
}

function startsProjection(token: SqlToken | undefined): boolean {
  return token?.value === "*" || startsExpression(token);
}

function hasIncompleteSelect(tokens: SqlToken[]): boolean {
  const firstProjection = projectionStart(tokens, 0);
  if (!isWord(tokens[0], "select") || !startsProjection(tokens[firstProjection])) return true;

  const last = tokens[tokens.length - 1];
  if (!last || (last.kind === "word" && CLAUSE_KEYWORDS.has(last.value)) || TRAILING_OPERATORS.has(last.value)) return true;

  let depth = 0;
  for (let tokenIndex = firstProjection; tokenIndex < tokens.length; tokenIndex += 1) {
    const token = tokens[tokenIndex];
    const next = tokens[tokenIndex + 1];

    if (token.value === "(") {
      if (next?.value === ")" && !isNameToken(tokens[tokenIndex - 1])) return true;
      depth += 1;
      continue;
    }
    if (token.value === ")") {
      depth -= 1;
      continue;
    }

    if (token.kind === "symbol" && hasIncompleteOperator(tokens, tokenIndex)) return true;
    if (token.value === "," && ["(", ","].includes(tokens[tokenIndex - 1]?.value)) return true;
    if (token.value === "," && next?.value === ")") return true;

    // Function arguments and grouped expressions can use the same words as outer SQL clauses.
    if (depth > 0) continue;
    if (token.value === "," && !startsProjection(next)) return true;
    if (token.kind !== "word") continue;
    if ((token.value === "from" || token.value === "join") && !isRelationStart(next)) return true;
    if (EXPRESSION_CLAUSES.has(token.value) && !startsExpression(next)) return true;
    if ((token.value === "limit" || token.value === "offset") && !startsExpression(next)) return true;
    if (token.value === "in" && next?.value !== "(") return true;
    if (token.value === "as" && !isNameToken(next) && next?.kind !== "literal") return true;
    if (token.value === "group" || token.value === "order") {
      if (!isWord(next, "by") || !startsExpression(tokens[tokenIndex + 2])) return true;
    }
    if (token.value === "union" || token.value === "intersect" || token.value === "except") {
      let following = tokenIndex + 1;
      if (isWord(tokens[following], "all") || isWord(tokens[following], "distinct")) following += 1;
      if (!isWord(tokens[following], "select") || !startsProjection(tokens[projectionStart(tokens, following)])) return true;
    }
  }

  return false;
}

function qualifiedNameEnd(tokens: SqlToken[], start: number): number | null {
  if (!isNameToken(tokens[start])) return null;
  if (tokens[start + 1]?.value !== ".") return start + 1;
  return isNameToken(tokens[start + 2]) ? start + 3 : null;
}

function isFromOrIn(token: SqlToken | undefined): boolean {
  return isWord(token, "from") || isWord(token, "in");
}

function classifyShow(tokens: SqlToken[]): DatabaseSqlClassification {
  const command = tokens[1]?.value;
  if (!isWord(tokens[1])) return "unknown";

  if (command === "create") {
    const objectTypes = ["table", "view", "database", "schema", "procedure", "function", "trigger", "event"];
    return objectTypes.some((value) => isWord(tokens[2], value)) && qualifiedNameEnd(tokens, 3) === tokens.length
      ? "read" : "unknown";
  }

  const modifier = ["full", "global", "session"].includes(command) ? command : undefined;
  const subjectIndex = modifier ? 2 : 1;
  const subject = tokens[subjectIndex]?.value;
  if (!isWord(tokens[subjectIndex])) return "unknown";
  const tableList = subject === "tables";
  const columns = ["columns", "fields"].includes(subject);
  const indexes = ["index", "indexes", "keys"].includes(subject);
  const sessionInfo = ["status", "variables"].includes(subject);
  const diagnostics = ["warnings", "errors"].includes(subject);
  const databaseList = ["databases", "schemas"].includes(subject);
  if (modifier === "full" && !tableList && !columns) return "unknown";
  if ((modifier === "global" || modifier === "session") && !sessionInfo) return "unknown";
  if (!tableList && !columns && !indexes && !sessionInfo && !diagnostics && !databaseList) return "unknown";

  let end = subjectIndex + 1;
  if (columns || indexes) {
    if (!isFromOrIn(tokens[end])) return "unknown";
    const tableEnd = qualifiedNameEnd(tokens, end + 1);
    if (tableEnd === null) return "unknown";
    end = tableEnd;
  }
  if ((tableList || columns || indexes) && isFromOrIn(tokens[end])) {
    if (!isNameToken(tokens[end + 1])) return "unknown";
    end += 2;
  }
  if (end === tokens.length) return "read";

  if (diagnostics) {
    if (!isWord(tokens[end], "limit")) return "unknown";
    const limits = tokens.slice(end + 1);
    if (limits[0]?.kind !== "number") return "unknown";
    if (limits.length === 1 || (limits.length === 3 && limits[1].value === "," && limits[2].kind === "number")) return "read";
    return "unknown";
  }
  if (!indexes && isWord(tokens[end], "like")) {
    return tokens[end + 1]?.kind === "literal" && end + 2 === tokens.length ? "read" : "unknown";
  }
  if (isWord(tokens[end], "where")) {
    // Validate the filter with the same preliminary checks as a SELECT predicate.
    const predicate: SqlToken[] = [{ kind: "word", value: "select" }, { kind: "number", value: "1" }, ...tokens.slice(end)];
    if (!hasIncompleteSelect(predicate) && !predicate.some(isWriteToken)) return "read";
  }
  return "unknown";
}

function isWriteToken(token: SqlToken): boolean {
  return token.kind === "word" && (WRITE_KEYWORDS.has(token.value) || ["into", "outfile", "dumpfile", "procedure"].includes(token.value));
}

function tokenizeSql(sql: string): SqlToken[] | null {
  if (sql.includes("\0")) return null;
  const tokens: SqlToken[] = [];
  let index = 0;
  let depth = 0;

  while (index < sql.length) {
    const char = sql[index];
    if (/\s/.test(char)) {
      index += 1;
      continue;
    }

    const nextAfterDashComment = sql[index + 2];
    const isDashComment = char === "-" && sql[index + 1] === "-" && nextAfterDashComment !== undefined
      && (/\s/.test(nextAfterDashComment) || nextAfterDashComment.charCodeAt(0) <= 32);
    if (char === "#" || isDashComment) {
      while (index < sql.length && sql[index] !== "\n") index += 1;
      continue;
    }

    if (char === "/" && sql[index + 1] === "*") {
      if (sql[index + 2] === "!") return null;
      const end = sql.indexOf("*/", index + 2);
      if (end < 0) return null;
      index = end + 2;
      continue;
    }

    if (char === ";") {
      tokens.push({ kind: "symbol", value: ";" });
      index += 1;
      continue;
    }

    if (char === "'" || char === '"' || char === "`") {
      const quote = char;
      const kind: SqlTokenKind = quote === "`" ? "identifier" : "literal";
      index += 1;
      let closed = false;
      while (index < sql.length) {
        if (sql[index] === "\\" && quote !== "`") {
          index += 2;
          continue;
        }
        if (sql[index] === quote) {
          if (sql[index + 1] === quote) {
            index += 2;
            continue;
          }
          index += 1;
          closed = true;
          break;
        }
        index += 1;
      }
      if (!closed) return null;
      tokens.push({ kind, value: "" });
      continue;
    }

    if (/[\p{L}_$]/u.test(char)) {
      const start = index;
      index += 1;
      while (index < sql.length && /[\p{L}\p{M}\p{N}_$]/u.test(sql[index])) index += 1;
      tokens.push({ kind: "word", value: sql.slice(start, index).toLowerCase() });
      continue;
    }

    if (/[0-9]/.test(char)) {
      const start = index;
      index += 1;
      while (index < sql.length && /[0-9]/.test(sql[index])) index += 1;
      tokens.push({ kind: "number", value: sql.slice(start, index) });
      continue;
    }

    const compoundOperator = COMPOUND_OPERATORS.find((operator) => sql.startsWith(operator, index));
    if (compoundOperator) {
      tokens.push({ kind: "symbol", value: compoundOperator });
      index += compoundOperator.length;
      continue;
    }

    if (char === "(") depth += 1;
    if (char === ")") {
      depth -= 1;
      if (depth < 0) return null;
    }
    tokens.push({ kind: "symbol", value: char });
    index += 1;
  }

  if (depth !== 0) return null;
  const semicolons = tokens.filter((token) => token.value === ";").length;
  if (semicolons > 1) return null;
  if (semicolons === 1 && tokens[tokens.length - 1]?.value !== ";") return null;
  if (semicolons === 1) tokens.pop();
  return tokens.length ? tokens : null;
}

export function classifyDatabaseSql(sql: string): DatabaseSqlClassification {
  const tokens = tokenizeSql(sql);
  if (!tokens) return "unknown";
  if (!isWord(tokens[0])) return "unknown";
  const first = tokens[0].value;
  if (first === "show") return classifyShow(tokens);
  if (first === "describe" || first === "desc") {
    const end = qualifiedNameEnd(tokens, 1);
    return end !== null && (end === tokens.length || (
      end + 1 === tokens.length && (isNameToken(tokens[end]) || tokens[end].kind === "literal")
    )) ? "read" : "unknown";
  }
  if (isWriteToken(tokens[0])) return "write";
  if (DDL_KEYWORDS.has(first)) return "ddl";

  let readTokens: SqlToken[] | null = null;
  if (first === "select") {
    readTokens = tokens;
  } else if (first === "with") {
    readTokens = selectAfterWith(tokens);
  } else if (first === "explain") {
    readTokens = isWord(tokens[1], "select")
      ? tokens.slice(1)
      : isWord(tokens[1], "with")
        ? selectAfterWith(tokens.slice(1))
        : null;
  }
  if (!readTokens || hasIncompleteSelect(readTokens)) return "unknown";

  if (tokens.some(isWriteToken)) return "write";
  return "read";
}

export function databaseSqlBlockReason(
  capabilities: ResourceCapabilities | undefined,
  sql: string,
): string | null {
  const classification = classifyDatabaseSql(sql);
  const readOnly = capabilities?.executeWrite === false || capabilities?.schemaMutation === false;
  if (classification === "unknown") {
    if (!readOnly) return null;
    return "无法确认该 SQL 为只读语句，已阻止执行。仅支持单条 SELECT、WITH 查询、SHOW、DESCRIBE 或 EXPLAIN SELECT。";
  }
  if (classification === "read" && capabilities?.executeRead === false) {
    return "当前连接不支持只读 SQL 查询。";
  }
  if (classification === "write" && capabilities?.executeWrite === false) {
    return "当前连接为只读，不支持执行写入 SQL。";
  }
  if (classification === "ddl" && capabilities?.schemaMutation === false) {
    return "当前连接为只读，不支持执行 DDL 或结构修改。";
  }
  if (classification === "ddl" && capabilities?.executeWrite === false) {
    return "当前连接为只读，不支持执行 DDL 或结构修改。";
  }
  return null;
}

export async function executeDatabaseSql<T>(
  capabilities: ResourceCapabilities | undefined,
  sql: string,
  invokeQuery: () => Promise<T>,
  onBlocked: (reason: string) => void,
): Promise<{ executed: false } | { executed: true; value: T }> {
  const reason = databaseSqlBlockReason(capabilities, sql);
  if (reason) {
    onBlocked(reason);
    return { executed: false };
  }
  return { executed: true, value: await invokeQuery() };
}
