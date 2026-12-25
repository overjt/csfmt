internal interface I<T> where T : I<T>
{
    abstract static int operator +(T x);
}

internal class C : I<C>
{
    static int I<C>.operator +(C x)
    {
        throw new System.NotImplementedException();
    }
}