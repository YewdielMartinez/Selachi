import type { Request } from "express";

@Injectable()
export class Repo<T extends { id: number }> implements Store<T> {
  private items: Map<number, T> = new Map();

  constructor(@Inject(TOKEN) private readonly name: string) {}

  async find<K extends keyof T>(id: number, key: K): Promise<T[K] | undefined> {
    return this.items.get(id)?.[key];
  }
}

type Pair<A, B = string> = [A, B];
enum Color { Red, Green }
export function identity<T>(value: T): T { return value; }
