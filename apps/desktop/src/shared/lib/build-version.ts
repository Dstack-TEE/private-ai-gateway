const RELOADED_FOR = "pap-reloaded-for";

/**
 * Whether a page of build `page` should reload to become the backend's build.
 * It answers yes once per backend version, remembered across the reload, so a
 * page that stays another build keeps working instead of reloading in a loop.
 */
export function shouldReload(backend: string, page: string | null, storage = () => window.sessionStorage): boolean {
  if (backend === page) return false;
  try {
    const remembered = storage();
    if (remembered.getItem(RELOADED_FOR) === backend) return false;
    remembered.setItem(RELOADED_FOR, backend);
    return true;
  } catch {
    // Without storage, a second reload could not be prevented.
    return false;
  }
}
