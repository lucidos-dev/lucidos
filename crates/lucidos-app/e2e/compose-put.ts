import type { Page, Response } from '@playwright/test';

export interface ComposePutExpectation {
  text: string;
  sideQuestionMode: boolean;
}

export function composePutCarries(postData: string | null, expected: ComposePutExpectation): boolean {
  if (!postData) return false;
  let body: { text?: unknown; selection?: { sideQuestionMode?: unknown } | null };
  try {
    body = JSON.parse(postData);
  } catch {
    return false;
  }
  return body.text === expected.text && body.selection?.sideQuestionMode === expected.sideQuestionMode;
}

export function waitForComposePut(page: Page, expected: ComposePutExpectation): Promise<Response> {
  return page.waitForResponse((res) => res.url().includes('/compose')
    && res.request().method() === 'PUT'
    && composePutCarries(res.request().postData(), expected));
}
