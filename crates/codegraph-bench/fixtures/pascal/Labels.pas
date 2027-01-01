unit Labels;

interface

function Find(P: PChar): Integer;
procedure After;

implementation

function Find(P: PChar): Integer;
label
  fnd, quit;
begin
  Result := 0;
  if P = nil then
    goto quit;
  if Match(P) then
    goto fnd;
  goto quit;
fnd:
  Result := 1;
quit:
end;

procedure After;
begin
  Finish(1);
end;

end.
