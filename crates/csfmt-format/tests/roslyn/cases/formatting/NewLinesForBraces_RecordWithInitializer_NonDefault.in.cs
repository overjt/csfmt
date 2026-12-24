
record R(int X);
class C
{
    void Goo(R r)
    {
        var r2 = r with
        {
            X = 0
        };
    }
}