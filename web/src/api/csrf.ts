let token: string | null = null;
export function getCsrf(): string | null { return token; }
export function setCsrf(t: string | null): void { token = t; }
