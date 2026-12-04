import React, { useState } from "react";

interface Props<T> {
  items: T[];
  render: (item: T) => React.ReactNode;
}

export function List<T extends object>({ items, render }: Props<T>) {
  const [count, setCount] = useState<number>(0);
  return (
    <ul className="list" onClick={() => setCount(count + 1)}>
      {items.map((it, i) => <li key={i}>{render(it)}</li>)}
    </ul>
  );
}
