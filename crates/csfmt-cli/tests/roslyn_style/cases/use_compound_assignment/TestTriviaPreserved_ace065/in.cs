public class C
{
    void M(int i)
    {
        M( /* Before */ i = i - 1 /* After */ );
    }
}