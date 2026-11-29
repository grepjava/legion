// The namespace a page of one namespace (Topology, Network) shows when the
// top bar has **All I can see**: the first the user may see that has
// Services. The admin's namespaces are listed, and which have Services
// followed, only while that choice is needed; `namespaces([])` is empty for
// the admin, who always got `default` before.
import { follow } from './api.ts';
import { namespaces, session } from './session.svelte.ts';
import { homeNamespace } from './topology.ts';

export class HomeNamespace {
  #all: string[] = $state([]);
  #withServices: string[] = $state([]);
  #listed = $state(false);

  /** `needed` says whether the pick is used now (no namespace chosen in the
   * page or the top bar); call it while a component is set up. */
  constructor(needed: () => boolean) {
    // Every namespace, for the admin: its choices, kept while on the page.
    $effect(() => {
      if (!session.me?.all) return;
      return follow(
        'Namespace',
        '',
        (o) => (this.#all = o.map((n) => n.metadata.name as string).sort()),
        () => (this.#all = [])
      );
    });
    $effect(() => {
      if (!session.me?.all || !needed()) return;
      this.#listed = false;
      return follow(
        'Service',
        '',
        (o) => {
          this.#withServices = [...new Set(o.map((s) => s.metadata.namespace as string))];
          this.#listed = true;
        },
        () => {
          this.#withServices = [];
          this.#listed = true;
        }
      );
    });
  }

  /** The namespaces the user may pick from. */
  get choices(): string[] {
    return namespaces(this.#all);
  }

  /** The namespace to show; empty while the admin's are still being read,
   * so the page does not show `default` first. */
  get name(): string {
    if (session.me?.all && !this.#listed) return '';
    return homeNamespace(this.choices, this.#withServices);
  }
}
