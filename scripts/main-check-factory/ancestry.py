from functools import lru_cache


class Ancestry:
    def __init__(self, history, fallback):
        self.parents = {}
        for line in history.splitlines():
            commit, *parents = line.split()
            self.parents[commit] = parents
        self.head = next(iter(self.parents))
        self.order = {sha: index for index, sha in enumerate(self.parents)}
        self.contains = lru_cache(maxsize=None)(self._contains)
        self.fallback = fallback

    def __contains__(self, sha):
        return sha in self.parents

    def _contains(self, tip, ancestor):
        if tip not in self or ancestor not in self:
            return self.fallback(tip, ancestor)
        target = self.order[ancestor]
        seen = set()
        pending = [tip]
        while pending:
            commit = pending.pop()
            if commit == ancestor:
                return True
            if commit in seen or self.order[commit] >= target:
                continue
            seen.add(commit)
            pending.extend(self.parents[commit])
        return False


class FoldDependencies:
    def __init__(self, graph, membership=None, ancestry=None):
        self.graph = graph
        self.membership = {} if membership is None else membership
        self.ancestry = {} if ancestry is None else ancestry

    def valid(self):
        return (
            all((sha in self.graph) == present for sha, present in self.membership.items())
            and all(self.graph.contains(tip, sha) == present
                    for (tip, sha), present in self.ancestry.items())
        )

    def __contains__(self, sha):
        present = sha in self.graph
        self.membership[sha] = present
        return present

    def contains(self, tip, sha):
        present = self.graph.contains(tip, sha)
        self.ancestry[tip, sha] = present
        return present
