import { expect, it } from 'vitest';
import ts from 'typescript';
import { credentialAnchor } from './credentialAnchor';
import anchorSource from './credentialAnchor.ts?raw';
import itemSource from './CredentialItem.tsx?raw';

it('imports nothing so store navigation can format an anchor without entering a component cycle', () => {
  expect(ts.preProcessFile(anchorSource, true, true).importedFiles).toEqual([]);
});

it('stamps the id-based credential anchor, never the editable service name', () => {
  expect(credentialAnchor('fixture-id')).toBe('accounts:credential:fixture-id');
  expect(itemSource).toMatch(/data-search-anchor=\{credentialAnchor\(credential\.id\)\}/);
});
