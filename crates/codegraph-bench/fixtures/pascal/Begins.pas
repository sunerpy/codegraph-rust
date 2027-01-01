unit Begins;

interface

procedure Click;
procedure After;

implementation

procedure Click;
var
  I: Integer;
{$IFDEF FOLDING}
  Index: Integer;
begin
  Fold(1);
  if I > 0 then
  begin
    Exit;
  end;
{$ELSE}
begin
{$ENDIF}
  Paint(1);
end;

procedure After;
begin
  Finish(1);
end;

end.
