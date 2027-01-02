export function scopeOf(node: Node): Document | ShadowRoot {
  const root = node.getRootNode();
  return root.nodeType === Node.DOCUMENT_FRAGMENT_NODE && 'host' in root ? root as ShadowRoot : node.ownerDocument!;
}

export function composedHosts(element: Element): Element[] {
  const chain = [element];
  for (let root = element.getRootNode(); 'host' in root; root = (root as ShadowRoot).host.getRootNode()) {
    chain.push((root as ShadowRoot).host);
  }
  return chain;
}
