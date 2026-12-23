export function dragCarriesFiles(types: DOMStringList | readonly string[]): boolean {
  return Array.from(types).includes('Files');
}
