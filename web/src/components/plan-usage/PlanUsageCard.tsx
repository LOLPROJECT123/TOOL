import React, { useEffect, useSyncExternalStore } from 'react';
import { createCard } from './card';
import { PlanUsageView } from './PlanUsageView';
import './plan-usage.css';

// One for the page: a change still on its way stays busy when the card is left.
const card = createCard();

export const PlanUsageCard: React.FC = () => {
  const view = useSyncExternalStore(card.subscribe, card.get);
  useEffect(() => {
    void card.open();
    return card.close;
  }, []);
  return <PlanUsageView view={view} card={card} />;
};
