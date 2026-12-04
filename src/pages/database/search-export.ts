const FORMULA_PREFIX = /^[\s\u0000-\u001f\u007f-\u009f\ufeff]*[=+\-@]/u;

function protectSpreadsheetText(value: string): string {
  return FORMULA_PREFIX.test(value) ? `'${value}` : value;
}

function protectNestedStrings(value: unknown): unknown {
  if (typeof value === "string") return protectSpreadsheetText(value);
  if (Array.isArray(value)) return value.map(protectNestedStrings);
  if (value && typeof value === "object") {
    return Object.fromEntries(
      Object.entries(value).map(([key, child]) => [key, protectNestedStrings(child)]),
    );
  }
  return value;
}

function csvCell(value: string): string {
  const safeValue = protectSpreadsheetText(value);
  return /[",\r\n]/.test(safeValue)
    ? `"${safeValue.replace(/"/g, '""')}"`
    : safeValue;
}

export function searchPageCsv(items: readonly Record<string, unknown>[]): string {
  return [
    ["_id", "_source"].map(csvCell).join(","),
    ...items.map((item) => {
      const id = typeof item._id === "string" ? item._id : "";
      const source = JSON.stringify(protectNestedStrings(item._source ?? item));
      return [id, source].map(csvCell).join(",");
    }),
  ].join("\r\n");
}
