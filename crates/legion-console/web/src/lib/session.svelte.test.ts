// What the console lets a user change or read, as the manager's authz.rs
// decides it: `npm test`.
import { afterEach, describe, expect, it } from 'vitest';
import {
  cannotRead,
  cannotWrite,
  needed,
  noteNamespace,
  session,
  writableNamespace
} from './session.svelte.ts';

const as = (namespaces: Record<string, string>, all = false) => {
  session.me = { name: 'u', role: 'user', all, namespaces, csrf: '' };
};

describe('what a user may do', () => {
  afterEach(() => {
    session.me = null;
  });

  it('takes the roles authz.rs takes', () => {
    expect(needed('read', 'Service')).toBe('view');
    expect(needed('read', 'Secret')).toBe('edit');
    expect(needed('write', 'Service')).toBe('edit');
    expect(needed('write', 'RoleBinding')).toBe('admin');
  });

  it('lets an edit user change a namespace’s objects, not its RoleBindings', () => {
    as({ shop: 'edit' });
    expect(cannotWrite('shop')).toBeNull();
    expect(cannotWrite('shop', 'Service')).toBeNull();
    expect(cannotWrite('shop', 'RoleBinding')).toContain('admin');
    expect(cannotWrite('other')).toContain('no role');
    expect(cannotWrite('')).not.toBeNull();
  });

  it('lets a view user read, not Secrets', () => {
    as({ shop: 'view' });
    expect(cannotRead('shop', 'Service')).toBeNull();
    expect(cannotRead('shop', 'Secret')).toContain('edit');
    expect(cannotWrite('shop')).toContain('view');
  });

  it('lets a namespace admin and the cluster admin do it all', () => {
    as({ shop: 'admin' });
    expect(cannotWrite('shop', 'RoleBinding')).toBeNull();
    as({}, true);
    expect(cannotWrite('', 'RoleBinding')).toBeNull();
    expect(cannotRead('anywhere', 'Secret')).toBeNull();
  });
});

describe('where something new goes', () => {
  afterEach(() => {
    session.me = null;
  });

  it('takes the chosen namespace if the user may write there', () => {
    as({ shop: 'edit', blog: 'edit' });
    expect(writableNamespace('shop')).toBe('shop');
  });

  it('else the first the user may write in, never default unasked', () => {
    as({ zoo: 'edit', blog: 'view', shop: 'admin' });
    expect(writableNamespace('')).toBe('shop');
    expect(writableNamespace('blog')).toBe('shop');
    as({ blog: 'view' });
    expect(writableNamespace('')).toBeNull();
    session.me = null;
    expect(writableNamespace('')).toBeNull();
  });

  it('is default for the cluster admin with none chosen', () => {
    as({}, true);
    expect(writableNamespace('')).toBe('default');
    expect(writableNamespace('jax2')).toBe('jax2');
  });

  it('keeps a note on a namespaced object in its namespace', () => {
    as({ shop: 'edit', blog: 'view' });
    expect(noteNamespace('shop')).toBe('shop');
    expect(noteNamespace('blog')).toBeNull();
    expect(cannotWrite('blog', 'Config')).toContain('view');
  });

  it('lets only the cluster admin note a Node, in default', () => {
    as({ default: 'edit' });
    expect(noteNamespace('')).toBeNull();
    expect(cannotWrite('', 'Config')).toContain('only an admin');
    as({}, true);
    expect(noteNamespace('')).toBe('default');
  });
});
