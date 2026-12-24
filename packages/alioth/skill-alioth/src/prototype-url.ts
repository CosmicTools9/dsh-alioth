/**
 * Single source for Alioth prototype preview URLs.
 *
 * Both the console byte server (`auth-web-alioth`, `GET /preview/<rel>`) and the
 * pipeline tools return links built here so a tool never emits a path that no
 * HTTP surface serves. Note: `/preview/...` requires an authenticated console
 * session for the owning namespace (401 when logged out, 404 cross-namespace).
 */

export function appPrototypeRel(namespace: string, appCode: string): string {
  return `Pre-Proc/${namespace}/Apps/${appCode}/prototype.html`;
}

export function prototypePreviewUrl(rel: string): string {
  return `/preview/${rel.split("/").map(encodeURIComponent).join("/")}`;
}
