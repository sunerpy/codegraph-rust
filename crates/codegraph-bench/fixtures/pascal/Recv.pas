unit Recv;

interface

type
  THandleBox = class
  public
    procedure Close;
  end;

  TDecoy = class
  public
    procedure Close;
  end;

procedure UseTyped(const AHandles: TArray<THandleBox>);

implementation

procedure THandleBox.Close;
begin
end;

procedure TDecoy.Close;
begin
end;

procedure UseTyped(const AHandles: TArray<THandleBox>);
begin
  for var lHandle: THandleBox in AHandles do
    lHandle.Close;
end;

end.
