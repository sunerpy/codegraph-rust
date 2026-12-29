import { memo } from 'react';
import styled from 'styled-components';

const BADGE_COLORS = { info: 'blue', warn: 'orange' };

function tone(kind) {
  return BADGE_COLORS[kind];
}

function areEqual(previous, next) {
  return previous.kind === next.kind;
}

function Button({ kind, children }) {
  return <button data-kind={kind}>{children}</button>;
}

const ToneButton = styled(Button)`
  color: ${(props) => tone(props.kind)};
`;

const QuietButton = memo(Button, areEqual);

export function Badge({ kind }) {
  return (
    <span title={BADGE_COLORS[kind]}>
      <ToneButton kind={kind}>{kind}</ToneButton>
      <QuietButton kind={kind} />
    </span>
  );
}
