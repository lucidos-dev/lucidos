export async function gatewayErrorReason(res: Response): Promise<string> {
  return (await gatewayErrorBody(res)).reason;
}

export async function gatewayErrorBody(res: Response): Promise<{ reason: string; reasonKind: string | null }> {
  try {
    const body = await res.json();
    const reasonKind = body?.reason_kind ?? body?.reason;
    return {
      reason: body?.error ? String(body.error) : res.statusText || `HTTP ${res.status}`,
      reasonKind: typeof reasonKind === 'string' ? reasonKind : null,
    };
  } catch {
  }
  return { reason: res.statusText || `HTTP ${res.status}`, reasonKind: null };
}
