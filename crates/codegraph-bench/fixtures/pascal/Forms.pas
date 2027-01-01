unit Forms;

interface

implementation

procedure Run(const D: TDictionary<string, TList<Integer>>; const L: TArray<TItem>);
begin
  for var P: TPair<string, TList<Integer>> in D do
    P.Value.Clear;
  for var Q: System.Generics.Collections.TPair<string, Integer> in Pairs do Q.Free;
  TParallel.For(0, 9, procedure(I: Integer)
    begin
      for var X in L do X.Reset;
    end);
  if Assigned(L) then for var Y in L do Y.Done;
end;

end.
