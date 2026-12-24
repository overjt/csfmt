
public class Test
{
    public object Method(int i)
        => i switch
        {
            1 => 'a',
            2 => 'b',
            _ => null,
        };
}